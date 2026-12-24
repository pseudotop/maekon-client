//! Opens a file on a drive letter under its exact path: no links, streams or other spellings.

use std::fs::{File, Metadata};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, Prefix};

use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
};

use super::Error;

/// Volume and both halves of the file index. A path can name another file later; these cannot.
pub(super) type FileIdentity = (u32, u32, u32);

/// The longest path Windows supports, in UTF-16 units.
const MAX_PATH_UNITS: u32 = 32_768;

pub(super) fn open(path: &Path) -> Result<File, Error> {
    let mut parts = path.components();
    let has_drive_letter = matches!(
        parts.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    // `a.md:b.txt` names a second stream inside `a.md`, which no file dialog shows.
    let names_stream = parts.any(|part| part.as_os_str().to_string_lossy().contains(':'));
    if !has_drive_letter || names_stream {
        return Err(Error::DisallowedPath);
    }
    // Windows would download a cloud-only file in order to read it.
    let cloud_only = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if metadata(path)?.file_attributes() & cloud_only != 0 {
        return Err(Error::Unavailable);
    }
    // This covers junctions, but not the folders of a cloud drive, which do not lead elsewhere.
    for part in path.ancestors() {
        if metadata(part)?.is_symlink() {
            return Err(Error::DisallowedPath);
        }
    }
    let file = File::open(path).map_err(|_| Error::Unavailable)?;
    // A link put in place after the loop above leads to another path, as does a short name, a
    // substituted drive or a network drive.
    let actual = final_path(&file)?;
    let actual = actual.strip_prefix(r"\\?\").unwrap_or(&actual);
    let expected = path
        .to_str()
        .ok_or(Error::DisallowedPath)?
        .replace('/', r"\");
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(Error::DisallowedPath);
    }
    Ok(file)
}

fn metadata(path: &Path) -> Result<Metadata, Error> {
    std::fs::symlink_metadata(path).map_err(|_| Error::Unavailable)
}

fn final_path(file: &File) -> Result<String, Error> {
    let mut buffer = vec![0; MAX_PATH_UNITS as usize];
    // SAFETY: the handle is open and the buffer holds as many units as stated.
    let length = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), MAX_PATH_UNITS, 0)
    };
    // A failure gives an empty path, which matches nothing. One that does not fit is reported as
    // longer than the buffer.
    let path = buffer.get(..length as usize).ok_or(Error::DisallowedPath)?;
    String::from_utf16(path).map_err(|_| Error::DisallowedPath)
}

pub(super) fn identity(file: &File) -> Result<FileIdentity, Error> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `information` is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(Error::Unavailable);
    }
    Ok((
        information.dwVolumeSerialNumber,
        information.nFileIndexHigh,
        information.nFileIndexLow,
    ))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{course_directory, read_now};
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_NORMAL};

    #[test]
    fn links_are_refused_anywhere_in_the_path() {
        let (_directory, root) = course_directory();
        let part = root.join("part");
        std::fs::create_dir(&part).unwrap();
        std::fs::write(part.join("course.md"), "text").unwrap();
        assert_eq!(read_now(&part.join("course.md")).as_deref(), Ok("text"));

        // Unlike a symbolic link, a junction needs no special privilege.
        for name in ["alias", "alias.md"] {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([&root.join(name), &part])
                .output()
                .unwrap();
            assert!(made.status.success());
        }
        for link in [root.join("alias").join("course.md"), root.join("alias.md")] {
            assert_eq!(read_now(&link), Err(Error::DisallowedPath), "{link:?}");
        }
    }

    #[test]
    fn another_spelling_of_the_path_is_refused() {
        let (_directory, root) = course_directory();
        std::fs::create_dir(root.join("part")).unwrap();
        let course = root.join("part").join("course.md");
        std::fs::write(&course, "text").unwrap();
        let mut stream = course.clone().into_os_string();
        stream.push(":hidden.md");
        std::fs::write(&stream, "hidden").unwrap();

        let plain = course.to_str().unwrap();
        assert_eq!(read_now(&course).as_deref(), Ok("text"));
        for same in [plain.replace('\\', "/"), plain.to_ascii_uppercase()] {
            assert_eq!(read_now(Path::new(&same)).as_deref(), Ok("text"), "{same}");
        }
        for other in [
            stream.into_string().unwrap(),
            format!(r"\\?\{plain}"),
            // The trailing dot is dropped, so this is the same file again.
            plain.replace(r"\part\", r"\part.\"),
        ] {
            // Windows itself accepts the name.
            std::fs::read(&other).unwrap();
            assert_eq!(
                read_now(Path::new(&other)),
                Err(Error::DisallowedPath),
                "{other}"
            );
        }
    }

    #[test]
    fn a_network_path_is_refused_without_looking_for_the_host() {
        // Looking for this host would fail, and the file would be reported as unavailable.
        let share = Path::new(r"\\host.invalid\courses\course.md");
        assert_eq!(read_now(share), Err(Error::DisallowedPath));
    }

    #[test]
    fn a_file_that_is_not_stored_locally_is_not_fetched() {
        let (_directory, root) = course_directory();
        let course = root.join("course.md");
        std::fs::write(&course, "text").unwrap();
        let name: Vec<u16> = course.as_os_str().encode_wide().chain([0]).collect();
        for (attribute, expected) in [
            (FILE_ATTRIBUTE_OFFLINE, Err(Error::Unavailable)),
            (FILE_ATTRIBUTE_NORMAL, Ok("text".to_owned())),
        ] {
            // SAFETY: `name` ends with NUL.
            assert_ne!(unsafe { SetFileAttributesW(name.as_ptr(), attribute) }, 0);
            assert_eq!(read_now(&course), expected);
        }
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

    #[test]
    fn a_missing_part_and_a_directory_are_unavailable() {
        let (_directory, root) = course_directory();
        std::fs::create_dir(root.join("folder.md")).unwrap();
        for path in [
            root.join("absent").join("course.md"),
            root.join("folder.md"),
        ] {
            assert_eq!(read_now(&path), Err(Error::Unavailable), "{path:?}");
        }
    }
}
