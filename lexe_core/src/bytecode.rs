// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

pub const BYTECODE_VERSION: &str = "lrt01";
pub const BYTECODE_COMPRESSED: u8 = b'c';
pub const BYTECODE_UNCOMPRESSED: u8 = b'u';
#[allow(dead_code)] // This file is also included by the build script.
pub(crate) const LARGE_BYTECODE: usize = 8 * 1024 * 1024;

macro_rules! define_extension {
    ($base:ident, $file:ident, $ext:expr) => {
        #[allow(dead_code)]
        pub const $base: &str = $ext;
        #[allow(dead_code)]
        pub const $file: &str = concat!(".", $ext);
    };
}

define_extension!(BYTECODE_EXT, BYTECODE_FILE_EXT, "lbt");
pub const SIGNATURE_LENGTH: usize = BYTECODE_VERSION.len() + 1;

#[allow(dead_code)]
pub fn add_bytecode_header(bytes: Vec<u8>, file_size: Option<u32>) -> Vec<u8> {
    let header_len = SIGNATURE_LENGTH + if file_size.is_some() { 4 } else { 0 };
    let mut compressed_bytes = Vec::with_capacity(header_len + bytes.len());
    compressed_bytes.extend_from_slice(BYTECODE_VERSION.as_bytes());
    if let Some(file_size) = file_size {
        compressed_bytes.push(BYTECODE_COMPRESSED);
        compressed_bytes.extend_from_slice(&file_size.to_le_bytes());
    } else {
        compressed_bytes.push(BYTECODE_UNCOMPRESSED)
    }
    compressed_bytes.extend_from_slice(&bytes);
    compressed_bytes
}
