use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{path}: {source}")]
    IoPath {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("not a valid disc image: {0}")]
    Format(String),
    #[error("{0}")]
    Invalid(String),
    #[error("operation cancelled")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn fmt(msg: impl Into<String>) -> Error {
    Error::Format(msg.into())
}

pub(crate) trait PathCtx<T> {
    fn at(self, p: &std::path::Path) -> Result<T>;
}
impl<T> PathCtx<T> for std::io::Result<T> {
    fn at(self, p: &std::path::Path) -> Result<T> {
        self.map_err(|source| Error::IoPath {
            path: p.to_path_buf(),
            source,
        })
    }
}
