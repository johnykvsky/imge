use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Replaces `path` with `data` without ever leaving a truncated file behind.
///
/// The data goes to a temporary file in the same directory, which is then renamed
/// over the target. Symlinks are followed; existing permissions and tags are kept.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let existing = fs::metadata(&target).ok().map(|m| m.permissions());
    if existing.as_ref().is_some_and(|p| p.readonly()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "file is read-only",
        ));
    }

    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let tmp = dir.join(format!(
        ".imge-tmp-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(data)?;
        if let Some(permissions) = existing {
            file.set_permissions(permissions)?;
            copy_user_attributes(&target, &file);
        }
        file.sync_all()?;
        fs::rename(&tmp, &target)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Copies the extended attributes that programs set, such as a file manager's tags.
/// Not every file system has them, so failing to copy is no error.
fn copy_user_attributes(from: &Path, to: &fs::File) {
    use rustix::fs::{XattrFlags, fsetxattr, getxattr, listxattr};

    // Neither the list nor a value can be larger.
    let mut names = vec![0; 1 << 16];
    let mut value = vec![0; 1 << 16];
    let Ok(len) = listxattr(from, &mut names[..]) else {
        return;
    };
    for name in names[..len].split(|&b| b == 0) {
        if name.starts_with(b"user.")
            && let Ok(len) = getxattr(from, name, &mut value[..])
        {
            let _ = fsetxattr(to, name, &value[..len], XattrFlags::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replaces_content_through_symlink_and_keeps_mode() {
        let dir = std::env::temp_dir().join(format!("imge_atomic_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("real.bin");
        let link = dir.join("link.bin");
        fs::write(&file, b"old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();

        write_atomic(&link, b"new").unwrap();

        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            2,
            "temp file left behind"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_tags() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};

        let file = std::env::temp_dir().join(format!("imge_atomic_tag_{}", std::process::id()));
        fs::write(&file, b"old").unwrap();
        let name = "user.xdg.tags";
        if setxattr(&file, name, b"holiday", XattrFlags::empty()).is_ok() {
            write_atomic(&file, b"new").unwrap();
            let mut value = [0; 32];
            let len = getxattr(&file, name, &mut value[..]).unwrap();
            assert_eq!(&value[..len], b"holiday");
        } else {
            eprintln!("skipped: no extended attributes in the temporary folder");
        }
        fs::remove_file(&file).unwrap();
    }

    #[test]
    fn refuses_read_only_target() {
        let file = std::env::temp_dir().join(format!("imge_atomic_ro_{}", std::process::id()));
        fs::write(&file, b"keep").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();

        assert!(write_atomic(&file, b"new").is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        fs::remove_file(&file).unwrap();
    }
}
