use std::{
    fs,
    io::{self, Read},
    path::Path,
    time::SystemTime,
};

/// File revision used to authorize deletion after delivery.
#[derive(Debug, PartialEq, Eq)]
pub struct FileStamp(Stamp);

#[derive(Debug, PartialEq, Eq)]
enum Stamp {
    Content(String),
    Metadata {
        identity: (u64, u64),
        changed: (i64, i64),
        modified: SystemTime,
        length: u64,
    },
}

impl FileStamp {
    pub(super) fn from_reader(reader: &mut dyn Read) -> io::Result<Self> {
        crate::history::sha256_reader(reader).map(|hash| Self(Stamp::Content(hash)))
    }

    pub(super) fn capture(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::other(
                "the capture path no longer refers to an ordinary file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Ok(Self(Stamp::Metadata {
                identity: (metadata.dev(), metadata.ino()),
                changed: (metadata.ctime(), metadata.ctime_nsec()),
                modified: metadata.modified()?,
                length: metadata.len(),
            }))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            // FILE_ATTRIBUTE_REPARSE_POINT, including junctions and links.
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(io::Error::other("the capture is a reparse point"));
            }
            let file = fs::File::open(path)?;
            let identity = winapi_util::file::information(&file)?;
            let metadata = file.metadata()?;
            Ok(Self(Stamp::Metadata {
                identity: (identity.volume_serial_number(), identity.file_index()),
                changed: (identity.creation_time().unwrap_or_default() as i64, 0),
                modified: metadata.modified()?,
                length: identity.file_size(),
            }))
        }
        #[cfg(not(any(unix, windows)))]
        Self::from_reader(&mut fs::File::open(path)?)
    }

    fn same_after_move(&self, moved: &Self) -> bool {
        // Renaming a file updates metadata change time on some filesystems.
        match (&self.0, &moved.0) {
            (
                Stamp::Metadata {
                    identity,
                    modified,
                    length,
                    ..
                },
                Stamp::Metadata {
                    identity: moved_identity,
                    modified: moved_modified,
                    length: moved_length,
                    ..
                },
            ) => (identity, modified, length) == (moved_identity, moved_modified, moved_length),
            _ => self == moved,
        }
    }

    pub(super) fn remove(&self, path: &Path) -> io::Result<()> {
        if Self::capture(path)? != *self {
            return Err(io::Error::other(
                "the capture changed during or after upload",
            ));
        }
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = tempfile::Builder::new()
            .prefix(".ssx-delete-recovery-")
            .tempdir_in(parent)?
            .keep();
        let held = directory.join("capture");
        if let Err(error) = fs::rename(path, &held) {
            let _ = fs::remove_dir(&directory);
            return Err(error);
        }

        let result = match Self::capture(&held) {
            Ok(moved) if self.same_after_move(&moved) => fs::remove_file(&held),
            Ok(_) => Err(io::Error::other(
                "a different file replaced the capture before deletion",
            )),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            if fs::hard_link(&held, path).is_err() {
                return Err(io::Error::other(format!(
                    "{error}. Recover the file from {}.",
                    held.display()
                )));
            }
            let _ = fs::remove_file(&held);
            let _ = fs::remove_dir(&directory);
            return Err(io::Error::other(error));
        }
        let _ = fs::remove_dir(&directory);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_requires_the_original_file_at_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.png");
        fs::write(&path, b"old capture").unwrap();
        let receipt = FileStamp::capture(&path).unwrap();
        fs::rename(&path, dir.path().join("original.png")).unwrap();
        fs::write(&path, b"replacement").unwrap();

        assert!(receipt.remove(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        FileStamp::capture(&path).unwrap().remove(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(dir.path().join("original.png")).unwrap(), b"old capture");
    }
}
