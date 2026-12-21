//! Published files and an authenticated window in a recording archive share
//! the same content checks. A buffered read never consults the filesystem.
use super::publish::{EVENTS_MEMBER, INPUT_MOVIE_MEMBER};
use crate::path_safety;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) type Buffered = BTreeMap<String, Arc<Vec<u8>>>;

pub(super) enum Members {
    Directory(PathBuf),
    Buffered(Buffered),
}

impl Members {
    pub fn directory(&self) -> Option<&Path> {
        match self {
            Self::Directory(path) => Some(path),
            Self::Buffered(_) => None,
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        match self {
            Self::Directory(path) => path.join(name).symlink_metadata().is_ok(),
            // A tar member can imply a directory without a directory header.
            Self::Buffered(files) => files.keys().any(|file| Path::new(file).starts_with(name)),
        }
    }

    pub fn events(&self) -> io::Result<Box<dyn Read + '_>> {
        match self {
            Self::Directory(path) => Ok(Box::new(path_safety::open_regular_member_no_follow(
                path,
                EVENTS_MEMBER,
            )?)),
            Self::Buffered(files) => Ok(Box::new(buffer(files, EVENTS_MEMBER)?)),
        }
    }

    pub fn read(&self, name: &str, limit: u64) -> io::Result<Cow<'_, [u8]>> {
        match self {
            Self::Directory(path) => {
                path_safety::read_bounded_regular_member(path, name, limit).map(Cow::Owned)
            }
            Self::Buffered(files) => {
                let bytes = buffer(files, name)?;
                if bytes.len() as u64 > limit {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "recording member exceeds its bound",
                    ));
                }
                Ok(Cow::Borrowed(bytes))
            }
        }
    }

    // A comparison can consume the last frame after the producer has
    // advanced. Keep only the terminal observations for a possible byte diff.
    pub fn terminal(&self) -> Self {
        match self {
            Self::Directory(path) => Self::Directory(path.clone()),
            Self::Buffered(files) => Self::Buffered(
                files
                    .iter()
                    .filter(|(path, _)| {
                        !matches!(path.as_str(), EVENTS_MEMBER | INPUT_MOVIE_MEMBER)
                    })
                    .map(|(path, bytes)| (path.clone(), Arc::clone(bytes)))
                    .collect(),
            ),
        }
    }
}

fn buffer<'a>(files: &'a Buffered, name: &str) -> io::Result<&'a [u8]> {
    files.get(name).map(|data| data.as_slice()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing recording member {name}"),
        )
    })
}
