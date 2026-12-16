mod common;

use common::create_order;
use crenspire_excel::{Cell, ExcelError, Export, Format, Import, Source, Table, cells, store, to_bytes};
use laravel::storage;
use laravel::stream::TryStreamExt;
use laravel::testing::prelude::*;

fn create_with_semicolons() -> Application {
    common::configure()
        .with_envs([("EXCEL_CSV_DELIMITER", ";"), ("EXCEL_CSV_BOM", "true")])
        .create()
}

#[laravel::test(app = common::create)]
async fn csv_downloads_stream_the_query_in_key_order(app: Application) -> laravel::Result<()> {
    create_order("A-1", "Ada", 1, 10.5).await?;
    create_order("A-2", "Grace, Hopper", 2, 20.0).await?;

    let response = app.get("/orders/export.csv").await;

    response.assert_ok().assert_download("orders.csv");
    assert_eq!(
        response.text(),
        "Number,Customer,Total\nA-1,Ada,10.5\nA-2,\"Grace, Hopper\",20\n"
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn xlsx_downloads_are_workbooks_with_headings_from_the_model(app: Application) -> laravel::Result<()> {
    create_order("A-1", "Ada", 3, 10.5).await?;

    let response = app.get("/orders/export.xlsx").await;
    response.assert_ok().assert_download("orders.xlsx");
    assert!(response.text().starts_with("PK\u{3}\u{4}"));

    // The test response only exposes its body as text, so read the same export back as bytes.
    let bytes = to_bytes(Table::query(common::Order::query()).with_title("Orders"), Format::Xlsx).await?;
    assert!(bytes.starts_with(b"PK\x03\x04"));

    let rows: Vec<_> = Import::new(Source::bytes(bytes))
        .sheet("Orders")
        .rows()
        .await?
        .try_collect()
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].number(), 2);
    assert_eq!(rows[0].get("number"), "A-1");
    assert_eq!(rows[0].get("quantity"), "3");
    assert_eq!(rows[0].get("total"), "10.5");

    Ok(())
}

#[laravel::test(app = common::create)]
async fn exports_are_stored_on_the_default_disk(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("local")?;

    let rows = store(
        Table::cells([cells!["A-1", 10.5], cells!["A-2", None::<f64>]]).with_headings(["Number", "Total"]),
        "exports/orders.csv",
    )
    .await?;

    assert_eq!(rows, 2);
    disk.assert_contents("exports/orders.csv", "Number,Total\nA-1,10.5\nA-2,\n")
        .await;

    Ok(())
}

#[laravel::test(app = create_with_semicolons)]
async fn csv_files_use_the_configured_delimiter_and_bom(_app: Application) -> laravel::Result<()> {
    let bytes = to_bytes(
        Table::cells([cells!["A;1", 2]]).with_headings(["Number", "Total"]),
        Format::Csv,
    )
    .await?;

    assert_eq!(bytes, "\u{FEFF}Number;Total\n\"A;1\";2\n".as_bytes());

    Ok(())
}

#[laravel::test(app = common::create)]
async fn workbooks_hold_a_tab_for_each_sheet(_app: Application) -> laravel::Result<()> {
    let sales = Export::sheets([
        Table::cells([cells!["A-1"]])
            .with_headings(["Order"])
            .with_title("Orders"),
        Table::cells([cells!["R-1"], cells!["R-2"]])
            .with_headings(["Refund"])
            .with_title("Refunds"),
    ]);
    let bytes = to_bytes(sales, Format::Xlsx).await?;

    let refunds: Vec<_> = Import::new(Source::bytes(bytes))
        .sheet("Refunds")
        .rows()
        .await?
        .try_collect()
        .await?;
    let numbers: Vec<_> = refunds.iter().map(|row| row.get("refund").to_owned()).collect();
    assert_eq!(numbers, ["R-1", "R-2"]);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_csv_file_holds_one_sheet(_app: Application) -> laravel::Result<()> {
    let sales = Export::new()
        .add(Table::cells([cells!["A-1"]]))
        .add(Table::cells([vec![Cell::Empty]]));

    let error = to_bytes(sales, Format::Csv)
        .await
        .expect_err("two sheets can't be one CSV file");

    assert!(matches!(
        error.downcast_ref::<ExcelError>(),
        Some(ExcelError::TooManySheets { sheets: 2, .. })
    ));

    Ok(())
}

#[laravel::test(app = common::create)]
async fn downloads_need_a_known_extension(_app: Application) -> laravel::Result<()> {
    let error =
        crenspire_excel::download(Table::cells([cells!["A-1"]]), "orders.pdf").expect_err("pdf isn't a spreadsheet");

    assert!(matches!(
        error.downcast_ref::<ExcelError>(),
        Some(ExcelError::UnknownFormat(_))
    ));

    Ok(())
}
