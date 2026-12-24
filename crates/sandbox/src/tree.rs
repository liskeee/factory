use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::mem;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::fs::{AtFlags, CWD, Mode, OFlags};

pub fn remove_tree(directory: &Path) -> io::Result<()> {
    mend_tree(directory, 0)?;
    match fs::remove_dir(directory) {
        // a link in its place goes too
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => fs::remove_file(directory),
        removed => removed,
    }
}

// Gives the user every right on each directory of the tree and empties those whose path below it has `reach` bytes or
// more, each name counted with its slash; a link is neither followed nor changed. A session runs as the user of the
// executor and may leave a directory that takes no write, as Go leaves its module cache, and a tree of any depth. So
// the walk does not call itself and holds one directory open at a time, from which it goes back up by `..`.
pub fn mend_tree(path: &Path, reach: usize) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Ok(());
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // the directory of the name, and the names of those in it
    let enter = |above: BorrowedFd, name: &OsStr, length| -> io::Result<(OwnedFd, Vec<OsString>)> {
        let found = rustix::fs::statat(above, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let mode = Mode::from_raw_mode(found.st_mode);
        if !mode.contains(Mode::RWXU) {
            rustix::fs::chmodat(above, name, mode | Mode::RWXU, AtFlags::empty())?;
        }
        let here = rustix::fs::openat(above, name, flags, Mode::empty())?;
        let mut inside = Vec::new();
        for entry in entries(&here)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                inside.push(entry.file_name());
            } else if length >= reach {
                rustix::fs::unlinkat(&here, entry.file_name(), AtFlags::empty())?;
            }
        }
        Ok((here, inside))
    };
    let identity = |directory: &OwnedFd| {
        rustix::fs::fstat(directory).map(|found| (found.st_dev, found.st_ino))
    };
    // the bytes of the path from the tree to the directory that is open
    let mut length = 0;
    let (mut here, mut inside) = enter(CWD, path.as_os_str(), length)?;
    // of each level above: which directory it is, the one that was entered in it and the others that are left
    let mut above = Vec::new();
    loop {
        if let Some(name) = inside.pop() {
            let level = identity(&here)?;
            length += name.len() + 1;
            let (entered, its) = enter(here.as_fd(), &name, length)?;
            here = entered;
            above.push((level, name, mem::replace(&mut inside, its)));
        } else if let Some((level, name, left)) = above.pop() {
            here = rustix::fs::openat(&here, "..", flags, Mode::empty())?;
            // where someone moved the directory meanwhile, the names that are left are not of this tree
            if identity(&here)? != level {
                return Err(io::Error::other("a directory was moved out of the tree"));
            }
            length -= name.len() + 1;
            if length >= reach {
                rustix::fs::unlinkat(&here, &name, AtFlags::REMOVEDIR)?;
            }
            inside = left;
        } else {
            return Ok(());
        }
    }
}

// What an opened directory holds, wherever its path leads meanwhile.
pub fn entries(directory: &OwnedFd) -> io::Result<fs::ReadDir> {
    fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_tree_with_a_directory_that_takes_no_write_is_removed_and_no_link_out_of_it_is_followed() {
        let root = std::env::temp_dir().join(format!("remove-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (tree, outside) = (root.join("tree"), root.join("outside"));
        fs::create_dir_all(tree.join("locked")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tree.join("locked/file"), "left by a session").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("locked/link")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for directory in [&tree.join("locked"), &outside] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o500)).unwrap();
        }
        remove_tree(&tree).unwrap();
        assert!(!tree.exists());
        std::os::unix::fs::symlink(&outside, &tree).unwrap();
        remove_tree(&tree).unwrap();
        assert!(!tree.is_symlink(), "a link in place of the tree stayed");
        assert_eq!(mode(&outside), 0o500);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_mended_tree_holds_nothing_in_a_directory_past_its_reach() {
        let root = std::env::temp_dir().join(format!("mend-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // whichever is walked second begins at the length that the first one ended at
        let directories = ["a", "a/b", "a/b/c", "z", "z/b", "z/b/c"];
        for directory in directories {
            fs::create_dir_all(root.join(directory)).unwrap();
            fs::write(root.join(directory).join("file"), "").unwrap();
        }
        let holds = || {
            directories.map(|directory| {
                fs::read_dir(root.join(directory)).map_or(0, |inside| inside.count())
            })
        };
        mend_tree(&root, "a/b/".len() + 1).unwrap();
        assert_eq!(holds(), [2, 2, 0, 2, 2, 0]);
        mend_tree(&root, "a/b/".len()).unwrap();
        assert_eq!(holds(), [2, 0, 0, 2, 0, 0]);
        fs::remove_dir_all(&root).unwrap();
    }
}
