use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{Dir, Mode, OFlags};

pub fn directory_beneath(root: &Path, parts: &[&str]) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = rustix::fs::open(root, flags, Mode::empty())?;
    for part in parts {
        directory = rustix::fs::openat(&directory, *part, flags, Mode::empty())?;
    }
    Ok(directory)
}

pub fn open_beneath(root: &Path, parts: &[&str], name: &str) -> io::Result<File> {
    let directory = directory_beneath(root, parts)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(rustix::fs::openat(&directory, name, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!("{name} is not a regular file")));
    }
    Ok(file)
}

pub(crate) fn names_beneath(
    root: &Path,
    parts: &[&str],
    at_most: usize,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory_beneath(root, parts)?)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name != "." && name != ".." {
            names.push(name);
        }
        if names.len() >= at_most {
            break;
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_anywhere_on_the_path_is_refused() {
        let root = std::env::temp_dir().join(format!("beneath-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home/projects")).unwrap();
        fs::create_dir_all(root.join("elsewhere")).unwrap();
        fs::write(root.join("elsewhere/secret"), "host\n").unwrap();
        fs::write(root.join("home/projects/real"), "ok\n").unwrap();
        symlink(root.join("elsewhere"), root.join("home/linked")).unwrap();
        symlink(
            root.join("elsewhere/secret"),
            root.join("home/projects/file"),
        )
        .unwrap();
        let home = root.join("home");
        assert!(open_beneath(&home, &["projects"], "real").is_ok());
        assert!(open_beneath(&home, &["linked"], "secret").is_err());
        assert!(open_beneath(&home, &["projects"], "file").is_err());
        assert_eq!(
            names_beneath(&home, &["projects"], 10).unwrap(),
            vec!["file".to_string(), "real".to_string()]
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
