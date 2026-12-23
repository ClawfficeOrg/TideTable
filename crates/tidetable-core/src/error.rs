use std::path::{Path, PathBuf};
use std::{fmt, io};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// Valid JSON, but the top level is not an object.
    NotAnObject {
        path: PathBuf,
    },
    /// Another process holds the lock and did not release it in time.
    LockTimeout {
        path: PathBuf,
        timeout: f64,
        /// " (held by pid 1 on host since ...)", or empty when the lock file is unreadable.
        held_by: String,
    },
}

impl Error {
    pub(crate) fn io(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
        move |source| Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Json { path, source } => {
                write!(f, "invalid JSON in {}: {source}", path.display())
            }
            Error::NotAnObject { path } => {
                write!(f, "{}: the top level is not a JSON object", path.display())
            }
            // Word for word what jsonio.LockTimeout says: it ends up in TKRun's log.
            Error::LockTimeout {
                path,
                timeout,
                held_by,
            } => write!(
                f,
                "could not acquire {} within {timeout}s{held_by}; \
                 delete it if no other agent is running",
                path.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Json { source, .. } => Some(source),
            _ => None,
        }
    }
}
