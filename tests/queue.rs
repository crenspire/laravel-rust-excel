mod common;

use common::create_order;
use crenspire_excel::{ExportStored, StoreExport, queue};
use laravel::testing::prelude::*;
use laravel::{event, storage};

#[laravel::test(app = common::create)]
async fn queued_exports_are_stored_and_announced(app: Application) -> laravel::Result<()> {
    let disk = storage::fake("local")?;
    let events = event::fake();
    create_order("A-1", "Ada", 1, 10.5).await?;

    app.job(StoreExport::new("orders", "exports/orders.csv").param("user_id", "7"))
        .await
        .assert_succeeded();

    disk.assert_contents("exports/orders.csv", "Number,Customer,Total\nA-1,Ada,10.5\n")
        .await;
    events.assert_dispatched_where::<ExportStored>(|stored| {
        stored.rows == 1 && stored.disk == "local" && stored.params["user_id"] == "7"
    });

    Ok(())
}

#[laravel::test(app = common::create)]
async fn unknown_exports_fail_the_job(app: Application) -> laravel::Result<()> {
    app.job(StoreExport::new("missing", "exports/missing.csv"))
        .await
        .assert_failed();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn queueing_checks_the_export_and_the_path(_app: Application) -> laravel::Result<()> {
    let jobs = laravel::queue::fake();

    assert!(queue(StoreExport::new("missing", "exports/a.csv")).await.is_err());
    assert!(queue(StoreExport::new("orders", "exports/a.pdf")).await.is_err());
    queue(StoreExport::new("orders", "exports/a.xlsx")).await?;

    jobs.assert_pushed_times::<StoreExport>(1);

    Ok(())
}
