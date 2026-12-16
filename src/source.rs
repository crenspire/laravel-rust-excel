//! Where an import reads its file from.

use std::fmt;
use std::io::{self, Read};
use std::path::PathBuf;

use futures_util::StreamExt as _;
use laravel::http::UploadedFile;
use laravel::storage::{Bytes, Disk};
use tokio::sync::mpsc;

use crate::config::ExcelConfig;
use crate::error::ExcelError;

/// A spreadsheet to import. Build one with [`Source::upload`], [`Source::disk`],
/// [`Source::on`], [`Source::path`], [`Source::bytes`], or [`Source::reader`].
///
/// The package reads a file that starts like a ZIP archive as XLSX, and any other file as CSV,
/// so it doesn't trust an uploaded file's name. Call [`Import::format`](crate::Import::format) to
/// choose the format yourself.
#[must_use = "a source does nothing until it's imported"]
pub struct Source(Inner);

enum Inner {
    Upload(Option<UploadedFile>),
    Disk { disk: DiskChoice, path: String },
    Path(PathBuf),
    Bytes(Vec<u8>),
    Reader(Box<dyn Read + Send>),
}

enum DiskChoice {
    Configured(Option<String>),
    Given(Disk),
}

impl Source {
    /// Reads an uploaded file from a validated form. `None`, as an optional file field gives when
    /// the user didn't choose a file, makes the import fail with [`ExcelError::NoFile`], a `422`.
    ///
    /// ```ignore
    /// #[laravel::input]
    /// #[validate(authenticated)]
    /// pub struct ImportContacts {
    ///     #[validate(required, extensions("csv", "xlsx"), max_kilobytes(10_240))]
    ///     file: Option<UploadedFile>,
    /// }
    ///
    /// let source = Source::upload(form.file);
    /// ```
    pub fn upload(file: impl Into<Option<UploadedFile>>) -> Self {
        Self(Inner::Upload(file.into()))
    }

    /// Reads the file at `path` on the disk that `EXCEL_DISK` names, or on the default disk.
    pub fn disk(path: impl Into<String>) -> Self {
        Self(Inner::Disk {
            disk: DiskChoice::Configured(None),
            path: path.into(),
        })
    }

    /// Reads the file at `path` on the disk named `disk`.
    pub fn disk_named(disk: impl Into<String>, path: impl Into<String>) -> Self {
        Self(Inner::Disk {
            disk: DiskChoice::Configured(Some(disk.into())),
            path: path.into(),
        })
    }

    /// Reads the file at `path` on `disk`.
    pub fn on(disk: &Disk, path: impl Into<String>) -> Self {
        Self(Inner::Disk {
            disk: DiskChoice::Given(disk.clone()),
            path: path.into(),
        })
    }

    /// Reads a local file, such as one a console command receives. Never build `path` from user
    /// input.
    pub fn path(path: impl Into<PathBuf>) -> Self {
        Self(Inner::Path(path.into()))
    }

    /// Reads a file that's already in memory.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(Inner::Bytes(bytes.into()))
    }

    /// Reads any reader, on a blocking thread. An XLSX workbook is read into memory first,
    /// because reading one needs to seek.
    pub fn reader(reader: impl Read + Send + 'static) -> Self {
        Self(Inner::Reader(Box::new(reader)))
    }

    /// Opens the source for the blocking thread that reads it.
    pub(crate) async fn open(self, config: &ExcelConfig) -> laravel::Result<Input> {
        match self.0 {
            Inner::Upload(None) => Err(ExcelError::NoFile.into()),
            Inner::Upload(Some(file)) => Ok(Input::Upload(file)),
            Inner::Path(path) => Ok(Input::Path(path)),
            Inner::Bytes(bytes) => Ok(Input::Bytes(bytes)),
            Inner::Reader(reader) => Ok(Input::Reader(reader)),
            Inner::Disk { disk, path } => {
                let disk = match disk {
                    DiskChoice::Configured(name) => config.resolve_disk(name.as_deref())?,
                    DiskChoice::Given(disk) => disk,
                };
                let file = disk.read_stream(&path).await?;
                let (sender, receiver) = mpsc::channel(8);
                let mut chunks = file.stream;

                // Feed the file to the blocking reader as it arrives...
                drop(laravel::task::spawn(async move {
                    while let Some(chunk) = chunks.next().await {
                        let chunk = chunk.map_err(|error| error.to_string());
                        let failed = chunk.is_err();
                        if sender.send(chunk).await.is_err() || failed {
                            break;
                        }
                    }
                }));

                Ok(Input::Reader(Box::new(ChannelReader {
                    receiver,
                    current: Bytes::new(),
                })))
            }
        }
    }
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Inner::Upload(file) => f.debug_tuple("Source::upload").field(file).finish(),
            Inner::Disk { path, .. } => f.debug_tuple("Source::disk").field(path).finish(),
            Inner::Path(path) => f.debug_tuple("Source::path").field(path).finish(),
            Inner::Bytes(bytes) => f.debug_tuple("Source::bytes").field(&bytes.len()).finish(),
            Inner::Reader(_) => f.debug_tuple("Source::reader").finish_non_exhaustive(),
        }
    }
}

/// An opened source, read on a blocking thread.
pub(crate) enum Input {
    /// An upload, kept alive until its temporary file is read.
    Upload(UploadedFile),
    Path(PathBuf),
    Bytes(Vec<u8>),
    Reader(Box<dyn Read + Send>),
}

/// Reads the chunks an async task sends, on a blocking thread.
struct ChannelReader {
    receiver: mpsc::Receiver<Result<Bytes, String>>,
    current: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            match self.receiver.blocking_recv() {
                Some(Ok(chunk)) => self.current = chunk,
                Some(Err(message)) => return Err(io::Error::other(message)),
                None => return Ok(0),
            }
        }
        let length = buffer.len().min(self.current.len());
        buffer[..length].copy_from_slice(&self.current[..length]);
        self.current = self.current.slice(length..);

        Ok(length)
    }
}
