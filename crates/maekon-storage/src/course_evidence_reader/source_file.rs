//! One complete, bounded read of a course file.

use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};
use std::time::{Instant, SystemTime};

use maekon_core::models::course_evidence::{CourseEvidenceError as Error, MAX_COURSE_BYTES};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix::{identity, open, FileIdentity};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{identity, open, FileIdentity};

/// The deadline is checked once per chunk.
const READ_CHUNK_BYTES: usize = 16_384;

/// What an approval is bound to: one file holding exactly these bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Fingerprint {
    identity: FileIdentity,
    pub(super) sha256: [u8; 32],
}

/// The buffer is wiped when this is dropped.
pub(super) struct SourceText {
    bytes: Zeroizing<Vec<u8>>,
    pub(super) fingerprint: Fingerprint,
}

impl SourceText {
    pub(super) fn as_str(&self) -> Result<&str, Error> {
        std::str::from_utf8(&self.bytes).map_err(|_| Error::UnsupportedFormat)
    }
}

/// Reads the whole file, or refuses it. An approved file must still be the same file with the
/// same bytes; another file is refused before any of it is read.
pub(super) fn read(
    path: &Path,
    approved: Option<Fingerprint>,
    deadline: Instant,
) -> Result<SourceText, Error> {
    check_path(path)?;
    let mut file = open(path)?;
    let version = FileVersion::of(&file)?;
    if approved.is_some_and(|approved| approved.identity != version.identity) {
        return Err(Error::Stale);
    }
    if version.length > MAX_COURSE_BYTES as u64 {
        return Err(Error::LimitExceeded);
    }
    let bytes = version.read_unchanged(path, &mut file, deadline)?;
    let fingerprint = Fingerprint {
        identity: version.identity,
        sha256: Sha256::digest(bytes.as_slice()).into(),
    };
    if approved.is_some_and(|approved| approved != fingerprint) {
        return Err(Error::Stale);
    }
    let text = SourceText { bytes, fingerprint };
    text.as_str()?;
    Ok(text)
}

fn check_path(path: &Path) -> Result<(), Error> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(Error::DisallowedPath);
    }
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    if ["txt", "md"]
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        Ok(())
    } else {
        Err(Error::UnsupportedFormat)
    }
}

/// Uses one buffer that never grows, because growing would leave a copy that is not wiped.
fn read_bytes(source: &mut impl Read, deadline: Instant) -> Result<Zeroizing<Vec<u8>>, Error> {
    // One byte more than allowed tells a full document from one that is too long.
    let mut bytes = Zeroizing::new(vec![0; MAX_COURSE_BYTES + 1]);
    let mut length = 0;
    loop {
        if Instant::now() >= deadline {
            return Err(Error::DeadlineExceeded);
        }
        let end = bytes.len().min(length + READ_CHUNK_BYTES);
        match source.read(&mut bytes[length..end]) {
            Ok(0) => break,
            Ok(count) => length += count,
            Err(_) => return Err(Error::Unavailable),
        }
    }
    if length > MAX_COURSE_BYTES {
        return Err(Error::LimitExceeded);
    }
    bytes.truncate(length);
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion {
    identity: FileIdentity,
    length: u64,
    modified: SystemTime,
}

impl FileVersion {
    fn of(file: &File) -> Result<Self, Error> {
        let metadata = file.metadata().map_err(|_| Error::Unavailable)?;
        if !metadata.is_file() {
            return Err(Error::DisallowedPath);
        }
        Ok(Self {
            identity: identity(file)?,
            length: metadata.len(),
            modified: metadata.modified().map_err(|_| Error::Unavailable)?,
        })
    }

    /// Reads this version from `source`. The path must still name it once it has been read.
    fn read_unchanged(
        self,
        path: &Path,
        source: &mut impl Read,
        deadline: Instant,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let bytes = read_bytes(source, deadline)?;
        if Self::of(&open(path)?)? != self {
            return Err(Error::Stale);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;
    use tempfile::TempDir;

    /// A directory spelled the way a file dialog returns it: no links, no short names.
    pub(super) fn course_directory() -> (TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let plain = root.to_str().unwrap().trim_start_matches(r"\\?\");
        let plain = PathBuf::from(plain);
        (directory, plain)
    }

    pub(super) fn read_now(path: &Path) -> Result<String, Error> {
        let text = read(path, None, soon())?;
        Ok(text.as_str()?.to_owned())
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[test]
    fn only_absolute_text_paths_without_parent_steps_are_considered() {
        let (_directory, root) = course_directory();
        for name in ["notes.txt", "notes.md", "NOTES.MD", "강의.Txt"] {
            assert_eq!(check_path(&root.join(name)), Ok(()), "{name}");
        }
        for name in ["notes.pdf", "notes.md.exe", "notes", ".md", "notes.mdx"] {
            assert_eq!(
                check_path(&root.join(name)),
                Err(Error::UnsupportedFormat),
                "{name}"
            );
        }
        for path in [
            PathBuf::from("notes.md"),
            PathBuf::from("../notes.md"),
            root.join("..").join("notes.md"),
            root.join("part").join("..").join("notes.md"),
        ] {
            assert_eq!(check_path(&path), Err(Error::DisallowedPath), "{path:?}");
        }
    }

    #[test]
    fn a_source_is_read_up_to_the_byte_limit_into_one_buffer() {
        let limit = MAX_COURSE_BYTES as u64;
        for length in [0, 1, READ_CHUNK_BYTES as u64, limit] {
            let bytes = read_bytes(&mut std::io::repeat(b'x').take(length), soon()).unwrap();
            assert_eq!(bytes.len() as u64, length);
            assert!(bytes.capacity() > MAX_COURSE_BYTES);
            assert!(bytes.iter().all(|byte| *byte == b'x'));
        }
        for length in [limit + 1, u64::MAX] {
            assert_eq!(
                read_bytes(&mut std::io::repeat(b'x').take(length), soon()).map(|_| ()),
                Err(Error::LimitExceeded)
            );
        }
    }

    #[test]
    fn reading_stops_at_the_deadline() {
        assert_eq!(
            read_bytes(&mut std::io::repeat(b'x'), Instant::now()).map(|_| ()),
            Err(Error::DeadlineExceeded)
        );
    }

    #[test]
    fn a_failing_device_is_reported_as_unavailable() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::Other.into())
            }
        }
        assert_eq!(
            read_bytes(&mut Broken, soon()).map(|_| ()),
            Err(Error::Unavailable)
        );
    }

    /// Runs a change to the file system when the first chunk is read.
    struct ChangedWhileRead<F>(File, Option<F>);

    impl<F: FnOnce()> Read for ChangedWhileRead<F> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if let Some(change) = self.1.take() {
                change();
            }
            self.0.read(buffer)
        }
    }

    #[test]
    fn a_file_changed_or_exchanged_while_it_is_read_is_stale() {
        let (_directory, root) = course_directory();
        let path = root.join("notes.md");
        let write = |path: &Path| {
            std::fs::write(path, "same text").unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        };
        let exchange = || {
            let copy = root.join("copy.md");
            write(&copy);
            std::fs::rename(&copy, &path).unwrap();
        };
        let changes: [(&dyn Fn(), Option<Error>); 4] = [
            (&|| (), None),
            (
                &|| std::fs::write(&path, "same text").unwrap(),
                Some(Error::Stale),
            ),
            (&exchange, Some(Error::Stale)),
            (
                &|| std::fs::remove_file(&path).unwrap(),
                Some(Error::Unavailable),
            ),
        ];
        for (index, (change, expected)) in changes.into_iter().enumerate() {
            write(&path);
            let file = open(&path).unwrap();
            let version = FileVersion::of(&file).unwrap();
            let mut source = ChangedWhileRead(file, Some(change));
            let refusal = version.read_unchanged(&path, &mut source, soon()).err();
            assert_eq!(refusal, expected, "change {index}");
        }
    }

    #[test]
    fn an_approval_holds_for_one_file_with_the_same_bytes() {
        let (_directory, root) = course_directory();
        let path = root.join("notes.md");
        std::fs::write(&path, "approved").unwrap();
        let approved = Some(read(&path, None, soon()).unwrap().fingerprint);
        let reread = || read(&path, approved, soon()).map(|text| text.as_str().unwrap().to_owned());
        assert_eq!(reread().as_deref(), Ok("approved"));

        std::fs::write(&path, "tampered").unwrap();
        assert_eq!(reread(), Err(Error::Stale));
        std::fs::write(&path, "approved").unwrap();
        assert_eq!(reread().as_deref(), Ok("approved"));

        // Another file is refused for what it is, before its size or content is looked at.
        let other = root.join("other.md");
        std::fs::write(&other, vec![0xff; MAX_COURSE_BYTES + 1]).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(reread(), Err(Error::Stale));
    }

    #[test]
    fn only_utf8_files_within_the_limit_are_returned() {
        let (_directory, root) = course_directory();
        let path = root.join("notes.md");
        std::fs::write(&path, "x".repeat(MAX_COURSE_BYTES)).unwrap();
        assert_eq!(read_now(&path).map(|text| text.len()), Ok(MAX_COURSE_BYTES));
        std::fs::write(&path, "x".repeat(MAX_COURSE_BYTES + 1)).unwrap();
        assert_eq!(read_now(&path), Err(Error::LimitExceeded));
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read_now(&path), Err(Error::UnsupportedFormat));
        assert_eq!(read_now(&root.join("absent.md")), Err(Error::Unavailable));
    }
}
