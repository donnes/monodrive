//! std's Unix extension traits, which the rest of the crate uses for names
//! as bytes and for `lstat`'s fields. On Unix they're std's own; on Windows
//! they answer from what Windows reports, as far as it can.

#[cfg(unix)]
pub use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
pub use std::os::unix::fs::{
    DirBuilderExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
};

#[cfg(windows)]
pub use windows::*;

/// Starting a child apart from this process's terminal.
pub trait CommandExt {
    /// Its own process group (on Windows, with no console window of its
    /// own), so Ctrl-C in a terminal doesn't reach it, and its whole group
    /// can be stopped.
    fn detached(&mut self) -> &mut Self;
}

impl CommandExt for std::process::Command {
    #[cfg(unix)]
    fn detached(&mut self) -> &mut Self {
        std::os::unix::process::CommandExt::process_group(self, 0)
    }

    #[cfg(windows)]
    fn detached(&mut self) -> &mut Self {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(
            self,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
        )
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::fs::MetadataExt as _;
    use std::time::UNIX_EPOCH;

    /// Names as bytes: WTF-8, as `as_encoded_bytes` gives them. Every byte
    /// string the crate turns back into a name came from one, or is UTF-8.
    pub trait OsStrExt {
        fn from_bytes(slice: &[u8]) -> &Self;
        fn as_bytes(&self) -> &[u8];
    }

    impl OsStrExt for OsStr {
        fn from_bytes(slice: &[u8]) -> &OsStr {
            match std::str::from_utf8(slice) {
                Ok(s) => OsStr::new(s),
                // Safety: not UTF-8, so it came from `as_encoded_bytes` (see above).
                Err(_) => unsafe { OsStr::from_encoded_bytes_unchecked(slice) },
            }
        }

        fn as_bytes(&self) -> &[u8] {
            self.as_encoded_bytes()
        }
    }

    pub trait OsStringExt {
        fn from_vec(vec: Vec<u8>) -> Self;
    }

    impl OsStringExt for OsString {
        fn from_vec(vec: Vec<u8>) -> OsString {
            match String::from_utf8(vec) {
                Ok(s) => s.into(),
                // Safety: as `OsStrExt::from_bytes`.
                Err(e) => unsafe { OsString::from_encoded_bytes_unchecked(e.into_bytes()) },
            }
        }
    }

    /// `lstat`'s fields. Windows has no owners or modes as Unix has them,
    /// and std doesn't give a file's index or volume without a handle: those
    /// read as zero, and `crate::disk::volume` names a path's volume instead.
    pub trait MetadataExt {
        fn size(&self) -> u64;
        fn mtime(&self) -> i64;
        fn mtime_nsec(&self) -> i64;
        fn ino(&self) -> u64;
        fn dev(&self) -> u64;
        fn nlink(&self) -> u64;
        fn mode(&self) -> u32;
        fn uid(&self) -> u32;
        fn gid(&self) -> u32;
        fn blocks(&self) -> u64;
    }

    impl MetadataExt for std::fs::Metadata {
        fn size(&self) -> u64 {
            self.len()
        }

        fn mtime(&self) -> i64 {
            since_epoch(self.modified()).0
        }

        fn mtime_nsec(&self) -> i64 {
            since_epoch(self.modified()).1
        }

        fn ino(&self) -> u64 {
            0
        }

        fn dev(&self) -> u64 {
            0
        }

        fn nlink(&self) -> u64 {
            1
        }

        fn mode(&self) -> u32 {
            const READONLY: u32 = 0x1;
            let t = self.file_type();
            if t.is_symlink() {
                0o120_777
            } else if t.is_dir() {
                0o040_755
            } else if self.file_attributes() & READONLY != 0 {
                0o100_444
            } else {
                0o100_644
            }
        }

        fn uid(&self) -> u32 {
            0
        }

        fn gid(&self) -> u32 {
            0
        }

        fn blocks(&self) -> u64 {
            self.len().div_ceil(512)
        }
    }

    fn since_epoch(t: std::io::Result<std::time::SystemTime>) -> (i64, i64) {
        t.ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or((0, 0), |d| {
                (d.as_secs() as i64, i64::from(d.subsec_nanos()))
            })
    }

    /// Windows reports no Unix sockets: its programs, Git's fsmonitor among
    /// them, listen on named pipes instead.
    pub trait FileTypeExt {
        fn is_socket(&self) -> bool;
    }

    impl FileTypeExt for std::fs::FileType {
        fn is_socket(&self) -> bool {
            false
        }
    }

    /// Windows creates folders and files with the folder's inherited
    /// permissions: a mode asks for nothing.
    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for std::fs::DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl OpenOptionsExt for std::fs::OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    pub trait FileExt {
        fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()>;
    }

    impl FileExt for std::fs::File {
        fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
            use std::os::windows::fs::FileExt as _;
            while !buf.is_empty() {
                match self.seek_read(buf, offset)? {
                    0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                    n => {
                        buf = &mut buf[n..];
                        offset += n as u64;
                    }
                }
            }
            Ok(())
        }
    }
}
