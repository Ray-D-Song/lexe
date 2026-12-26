// SPDX-License-Identifier: Apache-2.0
//! Pack pre-generated CLDR data at build time. For localized tables store
//! each distinct row separately, so a formatter never has to allocate JS
//! objects for the other locales.
use std::{collections::BTreeMap, env, fmt::Write, fs, path::PathBuf};

use serde_json::value::RawValue;

fn main() {
    let dir = PathBuf::from("src/ecma402/data");
    println!("cargo:rerun-if-changed={}", dir.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut tables = BTreeMap::new();
    for file in fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let bytes = fs::read(&path).unwrap();
        let mut fields: BTreeMap<&str, &RawValue> = serde_json::from_slice(&bytes).unwrap();
        if let (Some(map), Some(data)) = (fields.remove("map"), fields.remove("data")) {
            let rows: Vec<&RawValue> = serde_json::from_str(data.get()).unwrap();
            for (index, row) in rows.iter().enumerate() {
                tables.insert(format!("{name}/{index}"), row.get().as_bytes().to_vec());
            }
            tables.insert(name, map.get().as_bytes().to_vec());
        } else {
            tables.insert(name, bytes);
        }
    }
    let mut code = String::from(
        "fn locale_data(name: &str) -> Option<(&'static [u8], usize)> {
        static DATA: &[u8] = include_bytes!(\"tables.zst\");
        match name {\n",
    );
    let mut packed = Vec::new();
    let mut compressor = zstd::bulk::Compressor::new(17).unwrap();
    for (name, bytes) in tables {
        let start = packed.len();
        packed.extend(compressor.compress(&bytes).unwrap());
        writeln!(
            code,
            "{name:?} => Some((&DATA[{start}..{}], {})),",
            packed.len(),
            bytes.len()
        )
        .unwrap();
    }
    code.push_str("_ => None,\n}}\n");
    fs::write(out.join("tables.zst"), packed).unwrap();
    fs::write(out.join("tables.rs"), code).unwrap();
}
