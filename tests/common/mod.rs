//! A test application with the package, two tables, an export, and routes.
#![allow(dead_code)]

use crenspire_excel::{ExcelServiceProvider, Export, Import, Params, Source, Table, cells, download};
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Download, UploadedFile};
use laravel::model::{create, model};
use laravel::prelude::{Application, Valid};
use laravel::time::Timestamp;
use laravel::validation::Validate;
use serde::Deserialize;

laravel::db::migrations!(pub fn migrations = "tests/migrations");

/// A test-only model.
#[model]
pub struct Order {
    pub id: i64,
    pub number: String,
    pub customer: String,
    pub quantity: i64,
    pub total: f64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// An imported order, validated with the framework's rules.
#[derive(Debug, Deserialize, Validate)]
pub struct ImportedOrder {
    #[serde(rename = "Order Number")]
    #[validate(required)]
    pub number: String,
    #[validate(required)]
    pub customer: String,
    #[validate(min_value(1))]
    pub quantity: i64,
    pub total: f64,
}

/// An orders file: row 3 has no number, row 4's quantity isn't a number, row 5 is blank, and
/// row 6's quantity is below 1.
pub const ORDERS_CSV: &str = "Order Number,Customer,Quantity,Total\n\
    A-1,Ada,1,10.50\n\
    ,Grace,2,20\n\
    A-3,Linus,many,30\n\
    \n\
    A-6,Ken,0,40\n\
    A-7,Rob,7,70\n";

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("DATABASE_URL", "sqlite::memory:"), ("QUEUE_CONNECTION", "sync")])
        .with_providers(|providers| {
            providers.add(
                ExcelServiceProvider::new().export("orders", |_params: Params| async move {
                    Ok(Export::from(
                        Table::query(Order::query())
                            .with_headings(["Number", "Customer", "Total"])
                            .with_map(|order: Order| cells![order.number, order.customer, order.total]),
                    ))
                }),
            );
        })
        .with_migrations(migrations())
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/orders/export.csv", export_csv);
                route.get("/orders/export.xlsx", export_xlsx);
                route.post("/orders/import", import_orders);
            });
        })
        .refresh_database()
}

pub fn create() -> Application {
    configure().create()
}

pub async fn create_order(number_: &str, customer_: &str, quantity_: i64, total_: f64) -> laravel::Result<Order> {
    create!(Order {
        number: number_,
        customer: customer_,
        quantity: quantity_,
        total: total_,
    })
    .await
}

pub async fn export_csv() -> laravel::Result<Download> {
    let orders = Table::query(Order::query())
        .with_headings(["Number", "Customer", "Total"])
        .with_map(|order: Order| cells![order.number, order.customer, order.total]);

    download(orders, "orders.csv")
}

pub async fn export_xlsx() -> laravel::Result<Download> {
    download(Table::query(Order::query()).with_title("Orders"), "orders.xlsx")
}

#[laravel::input]
#[validate(anyone)]
pub struct ImportOrders {
    file: Option<UploadedFile>,
}

pub async fn import_orders(Valid(form): Valid<ImportOrders>) -> laravel::Result<String> {
    let result = Import::new(Source::upload(form.file))
        .validated_chunks(|rows: Vec<ImportedOrder>| async move {
            for row in rows {
                create_order(&row.number, &row.customer, row.quantity, row.total).await?;
            }
            Ok(())
        })
        .await?;

    Ok(format!("imported {} failed {}", result.imported, result.failures.len()))
}
