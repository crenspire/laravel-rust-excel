mod common;

use std::collections::BTreeMap;

use common::{ImportedOrder, ORDERS_CSV, Order, create_order};
use crenspire_excel::{ExcelError, FailuresError, Import, Row, Source};
use laravel::db;
use laravel::http::client::Attachment;
use laravel::stream::TryStreamExt;
use laravel::testing::prelude::*;
use laravel::validation::InvalidInput;

async fn rows(import: Import) -> laravel::Result<Vec<Row>> {
    import.rows().await?.try_collect().await
}

#[laravel::test(app = common::create)]
async fn rows_are_keyed_by_snake_case_headings(_app: Application) -> laravel::Result<()> {
    let rows = rows(Import::new(Source::bytes(ORDERS_CSV))).await?;

    assert_eq!(rows.len(), 5, "the blank row is skipped");
    assert_eq!(rows[0].number(), 2);
    assert_eq!(rows[0].get("order_number"), "A-1");
    assert_eq!(rows[0].get("Order Number"), "A-1");
    assert_eq!(rows[0].get("total"), "10.50");
    assert_eq!(rows[3].number(), 6, "the row after the blank row keeps its number");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn headings_may_sit_below_other_rows_and_keep_their_case(_app: Application) -> laravel::Result<()> {
    let file = "Orders export\n\nName,Email\nTaylor,taylor@example.com\n";

    let rows = rows(Import::new(Source::bytes(file)).heading_row(3).keep_headings()).await?;

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].number(), 4);
    assert_eq!(rows[0].find("Email"), Some("taylor@example.com"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn files_without_headings_are_keyed_by_column_letter(_app: Application) -> laravel::Result<()> {
    let rows = rows(Import::new(Source::bytes("a,b\nc,d\n")).without_headings()).await?;

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get("a"), "a");
    assert_eq!(rows[1].get("b"), "d");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn imports_validate_rows_and_report_their_numbers(_app: Application) -> laravel::Result<()> {
    let result = Import::new(Source::bytes(ORDERS_CSV))
        .chunk_size(1)
        .validated_chunks(|rows: Vec<ImportedOrder>| async move {
            for row in rows {
                create_order(&row.number, &row.customer, row.quantity, row.total).await?;
            }
            Ok(())
        })
        .await?;

    assert_eq!(result.imported, 2);
    assert_eq!(Order::query().count().await?, 2);

    let failed: BTreeMap<u64, &str> = result
        .failures
        .iter()
        .map(|failure| (failure.row, failure.column.as_str()))
        .collect();
    assert_eq!(failed.keys().copied().collect::<Vec<_>>(), [3, 4, 6]);
    assert_eq!(failed[&4], "quantity");

    let failures = result.error().expect("some rows failed");
    let errors = failures.invalid_input();
    assert!(errors.errors().keys().any(|key| key == "rows.4.quantity"));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn row_validators_run_alongside_decoding(_app: Application) -> laravel::Result<()> {
    let result = Import::new(Source::bytes("Name,Email\nAda,\nGrace,grace@example.com\n"))
        .validate_with(|row| {
            let mut errors = InvalidInput::new();
            if row.get("email").is_empty() {
                errors.add("email", "Give each contact an email address.");
            }
            errors
        })
        .chunks(|rows: Vec<BTreeMap<String, String>>| async move {
            assert_eq!(rows.len(), 1);
            Ok(())
        })
        .await?;

    assert_eq!(result.imported, 1);
    assert_eq!(result.summary(), ["Row 2: email: Give each contact an email address."]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn all_or_nothing_imports_roll_back_when_a_row_fails(_app: Application) -> laravel::Result<()> {
    let error = Import::new(Source::bytes(ORDERS_CSV))
        .chunk_size(1)
        .all_or_nothing()
        .validated_chunks(|rows: Vec<ImportedOrder>| async move {
            for row in rows {
                create_order(&row.number, &row.customer, row.quantity, row.total).await?;
            }
            Ok(())
        })
        .await
        .expect_err("invalid rows roll the import back");

    let failures = error.downcast_ref::<FailuresError>().expect("the failures");
    assert!(failures.failures.iter().any(|failure| failure.row == 4));
    assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(Order::query().count().await?, 0);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn rows_can_be_inserted_into_a_table(_app: Application) -> laravel::Result<()> {
    let result = Import::new(Source::bytes(
        "Name,Email\nAda,ada@example.com\n\nGrace,grace@example.com\n",
    ))
    .into_table("contacts")
    .await?;

    assert_eq!(result.imported, 2);
    assert_eq!(db::table("contacts").count().await?, 2);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_missing_upload_is_a_422(_app: Application) -> laravel::Result<()> {
    let Err(error) = Import::new(Source::upload(None::<laravel::http::UploadedFile>))
        .rows()
        .await
    else {
        panic!("no file was chosen, so the import should fail");
    };

    assert!(matches!(error.downcast_ref::<ExcelError>(), Some(ExcelError::NoFile)));
    assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn files_that_arent_workbooks_are_unreadable(_app: Application) -> laravel::Result<()> {
    let error = rows(Import::new(Source::bytes(b"PK\x03\x04not a zip".to_vec())))
        .await
        .expect_err("a broken workbook");

    assert!(matches!(
        error.downcast_ref::<ExcelError>(),
        Some(ExcelError::Unreadable(_))
    ));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn uploads_are_imported_through_a_route(app: Application) -> laravel::Result<()> {
    let response = app
        .post("/orders/import")
        .attach(
            "file",
            Attachment::from_data(ORDERS_CSV.as_bytes().to_vec(), "orders.csv"),
        )
        .await;

    response.assert_ok();
    assert!(response.text().starts_with("imported 2 failed "));
    assert_eq!(Order::query().count().await?, 2);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_import_command_inserts_a_files_rows(app: Application) -> laravel::Result<()> {
    app.command("excel:import tests/fixtures/contacts.csv contacts")
        .await
        .assert_successful()
        .assert_error_output_contains("Imported 2 rows into contacts.");

    assert_eq!(db::table("contacts").count().await?, 2);

    Ok(())
}
