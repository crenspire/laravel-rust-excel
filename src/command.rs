//! The `excel:import` command.

use std::path::PathBuf;

use laravel::console::{Console, command};

use crate::import::Import;
use crate::source::Source;

/// Import the rows of an XLSX or CSV file into a database table.
///
/// The file's snake_case headings are the table's columns. Rows that fail are listed, and the
/// command then exits with status 1:
///
/// ```shell
/// laravel excel:import storage/imports/contacts.csv contacts
/// laravel excel:import --disk=s3 --sheet=Contacts imports/contacts.xlsx contacts
/// laravel excel:import --all-or-nothing contacts.csv contacts
/// ```
#[command("excel:import")]
pub async fn import_command(
    /// The file to import: a local path, or a path on the disk that --disk names.
    file: String,
    /// The table to insert the rows into.
    table: String,
    /// Read the file from this storage disk instead of a local path.
    #[arg(long)]
    disk: Option<String>,
    /// The XLSX sheet to read, instead of the first.
    #[arg(long)]
    sheet: Option<String>,
    /// Import nothing if any row fails.
    #[arg(long)]
    all_or_nothing: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let source = match disk {
        Some(disk) => Source::disk_named(disk, file),
        None => Source::path(PathBuf::from(file)),
    };
    let mut import = Import::new(source);
    if let Some(sheet) = sheet {
        import = import.sheet(sheet);
    }
    if all_or_nothing {
        import = import.all_or_nothing();
    }

    let result = match import.into_table(&table).await {
        Ok(result) => result,
        Err(error) => {
            if let Some(failures) = error.downcast_ref::<crate::FailuresError>() {
                list(console, &failures.failures);
                console.error(format!("{failures} Nothing was imported."));
                return Ok(1);
            }
            return Err(error);
        }
    };

    console.info(format!("Imported {} rows into {table}.", result.imported));
    if result.failed() {
        list(console, &result.failures);
        console.error("Some rows were invalid and weren't imported.");
        return Ok(1);
    }

    Ok(0)
}

fn list(console: &mut Console, failures: &[crate::Failure]) {
    console.table(
        ["Row", "Column", "Problem"],
        failures.iter().map(|failure| {
            [
                failure.row.to_string(),
                failure.column.clone(),
                failure.messages.join(" "),
            ]
        }),
    );
}
