//! Snapshot files must match the version and bootstrap code of this binary.
//! Validate before initializing any VM. We can then share the identical
//! read-only embedded copy between all isolates instead of trusting a file.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
};

use lexe_core::startup::DEFAULT;

pub fn prepare(args: &[String]) -> io::Result<bool> {
    let build = lexe_process::has_exec_flag("--build-snapshot");
    let path = lexe_process::exec_option("--snapshot-blob");
    if !build && path.is_none() {
        return Ok(false);
    }
    if lexe_process::has_exec_flag("--no-node-snapshot") {
        return Err(io::Error::other(
            "--no-node-snapshot conflicts with snapshot options",
        ));
    }
    let path = path.as_deref().unwrap_or("snapshot.blob");
    let access = if build { "fs.write" } else { "fs.read" };
    if !lexe_utils::permissions::has(access, Some(path)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("ERR_ACCESS_DENIED: {access} {path}"),
        ));
    }
    if build {
        if args != ["node:generate_default_snapshot"] {
            return Err(io::Error::other(
                "Lexe supports --build-snapshot only for node:generate_default_snapshot",
            ));
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(path)?;
        file.write_all(DEFAULT)?;
    } else {
        let mut contents = Vec::with_capacity(DEFAULT.len() + 1);
        File::open(path)?
            .take((DEFAULT.len() + 1) as u64)
            .read_to_end(&mut contents)?;
        if contents != DEFAULT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Startup snapshot does not match this Lexe build",
            ));
        }
    }
    Ok(build)
}
