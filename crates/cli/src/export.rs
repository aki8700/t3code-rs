use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};
use uuid::Uuid;

pub(super) fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_private_file_with(path, contents, |file, bytes| file.write_all(bytes))
}

pub(super) fn write_private_file_with(
    path: &Path,
    contents: &[u8],
    write: impl FnOnce(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "export destination {} is not a regular file",
                    path.display()
                ),
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    path.file_name().ok_or_else(|| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            format!("export destination {} has no file name", path.display()),
        )
    })?;

    let (temp_path, mut file) = loop {
        let temp_name = format!(".t3d-export-{}.tmp", Uuid::new_v4());
        let temp_path = parent.join(temp_name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp_path) {
            Ok(file) => break (temp_path, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let write_result = write(&mut file, contents)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    drop(file);
    let result = write_result.and_then(|()| fs::rename(&temp_path, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}
