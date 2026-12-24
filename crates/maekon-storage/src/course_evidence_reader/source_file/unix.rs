//! Opens a path one name at a time, so that no part of it can be a link.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::ops::BitOr;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use super::Error;

/// Device and inode. A path can name another file later; these cannot.
pub(super) type FileIdentity = (u64, u64);

pub(super) fn open(path: &Path) -> Result<File, Error> {
    let mut names = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .peekable();
    let mut current = File::open("/").map_err(|_| Error::Unavailable)?;
    while let Some(name) = names.next() {
        let name = CString::new(name.as_bytes()).map_err(|_| Error::DisallowedPath)?;
        // Without O_NONBLOCK a named pipe would wait here for a writer.
        let kind = if names.peek().is_some() {
            libc::O_DIRECTORY
        } else {
            libc::O_NONBLOCK
        };
        let flags = libc::O_RDONLY
            .bitor(libc::O_CLOEXEC)
            .bitor(libc::O_NOFOLLOW)
            .bitor(kind);
        // SAFETY: `current` is an open descriptor and `name` ends with NUL.
        let descriptor = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if descriptor == -1 {
            return Err(refusal(&io::Error::last_os_error()));
        }
        // SAFETY: `openat` returned this descriptor and nothing else owns it.
        current = unsafe { File::from_raw_fd(descriptor) };
    }
    Ok(current)
}

/// A link is refused as a path; the system reports one as `ELOOP`, or as `ENOTDIR` where a
/// directory was expected. Anything else means that the file cannot be read now.
fn refusal(error: &io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR) => Error::DisallowedPath,
        _ => Error::Unavailable,
    }
}

pub(super) fn identity(file: &File) -> Result<FileIdentity, Error> {
    let metadata = file.metadata().map_err(|_| Error::Unavailable)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{course_directory, read_now};
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn links_are_refused_anywhere_in_the_path() {
        let (_directory, root) = course_directory();
        let part = root.join("part");
        std::fs::create_dir(&part).unwrap();
        let course = part.join("course.md");
        std::fs::write(&course, "text").unwrap();
        assert_eq!(read_now(&course).as_deref(), Ok("text"));

        symlink(&course, part.join("alias.md")).unwrap();
        assert_eq!(read_now(&part.join("alias.md")), Err(Error::DisallowedPath));
        symlink(&part, root.join("alias")).unwrap();
        assert_eq!(
            read_now(&root.join("alias").join("course.md")),
            Err(Error::DisallowedPath)
        );
    }

    #[test]
    fn a_missing_part_is_unavailable_and_only_a_file_is_read() {
        let (_directory, root) = course_directory();
        assert_eq!(
            read_now(&root.join("absent").join("course.md")),
            Err(Error::Unavailable)
        );
        std::fs::write(root.join("file.md"), "text").unwrap();
        assert_eq!(
            read_now(&root.join("file.md").join("course.md")),
            Err(Error::DisallowedPath)
        );
        let pipe = root.join("pipe.md");
        let name = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` ends with NUL and lies in this test's own directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(read_now(&pipe), Err(Error::DisallowedPath));
        std::fs::create_dir(root.join("folder.md")).unwrap();
        assert_eq!(
            read_now(&root.join("folder.md")),
            Err(Error::DisallowedPath)
        );
    }

    #[test]
    fn two_names_of_one_file_share_an_identity() {
        let (_directory, root) = course_directory();
        let [first, second, other] = ["a.md", "b.md", "c.md"].map(|name| root.join(name));
        std::fs::write(&first, "same").unwrap();
        std::fs::hard_link(&first, &second).unwrap();
        std::fs::write(&other, "same").unwrap();
        let of = |path: &Path| identity(&open(path).unwrap()).unwrap();
        assert!(of(&first) == of(&second));
        assert!(of(&first) != of(&other));
    }
}
