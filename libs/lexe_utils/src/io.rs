// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

macro_rules! define_extension {
    ($base:ident, $file:ident, $ext:expr) => {
        #[allow(dead_code)]
        pub const $base: &str = $ext;
        #[allow(dead_code)]
        pub const $file: &str = concat!(".", $ext);
    };
}

define_extension!(BYTECODE_EXT, BYTECODE_FILE_EXT, "lbt");

macro_rules! define_supported_extensions {
    // Accepts a list of supported extensions and a single additional constant extension
    ($constant_ext:ident, $($ext:literal),*) => {
        // Define the array of extensions as a constant
        pub const SUPPORTED_EXTENSIONS: &[&str] = &[$($ext),*, $constant_ext];

        pub const JS_EXTENSIONS: &[&str] = &[$($ext),*];

        // Define the function `is_supported_ext` using a match statement
        pub fn is_supported_ext(ext: &str) -> bool {
            matches!(ext, $($ext)|* | $constant_ext | ".ts" | ".mts" | ".cts")
        }
    };
}

define_supported_extensions!(BYTECODE_FILE_EXT, ".js", ".mjs", ".cjs", ".node");

/// Duplicate an externally supplied descriptor while preserving ownership
/// (and without a window in which a concurrent spawn could inherit the copy).
#[cfg(unix)]
pub fn duplicate_fd(fd: i32) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: fcntl validates the descriptor. On success we own the new fd.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(copy) })
}
