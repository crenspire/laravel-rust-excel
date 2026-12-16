mod common;

use laravel::testing::prelude::*;

async fn boot_error(envs: [(&'static str, &'static str); 1]) -> String {
    common::configure()
        .with_envs(envs)
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string()
}

#[laravel::test]
async fn invalid_settings_stop_the_application_from_booting() {
    assert!(
        boot_error([("EXCEL_CHUNK_SIZE", "0")])
            .await
            .contains("EXCEL_CHUNK_SIZE")
    );
    assert!(
        boot_error([("EXCEL_CSV_DELIMITER", "ab")])
            .await
            .contains("EXCEL_CSV_DELIMITER")
    );
    assert!(boot_error([("EXCEL_DISK", "missing")]).await.contains("EXCEL_DISK"));
}

#[laravel::test(app = common::create)]
async fn valid_settings_boot(_app: Application) {
    let config = laravel::config();
    let excel = config.section::<crenspire_excel::ExcelConfig>();

    assert_eq!(excel.chunk_size, 1000);
    assert_eq!(excel.csv_delimiter, ",");
}
