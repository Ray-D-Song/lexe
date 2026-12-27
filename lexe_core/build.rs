// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::{
    collections::HashSet,
    env,
    error::Error,
    fs::{self, File},
    io::Write,
    io::{self, BufWriter},
    path::{Path, PathBuf},
    process::Command,
    result::Result as StdResult,
};

use rquickjs::{CatchResultExt, CaughtError, Context, Module, Runtime, WriteOptions};
use walkdir::WalkDir;

const BUNDLE_JS_DIR: &str = "../bundle/js";
const PREBUILD_DICT_PATH: &str = "../prebuild/compression.dict";

include!("src/bytecode.rs");

macro_rules! info {
    ($($tokens: tt)*) => {
        println!("cargo:info={}", format!($($tokens)*))
    }
}

macro_rules! rerun_if_changed {
    ($file: expr) => {
        println!("cargo:rerun-if-changed={}", $file)
    };
}

include!("src/compiler_common.rs");

fn main() -> StdResult<(), Box<dyn Error>> {
    lexe_build::set_nightly_cfg();

    rerun_if_changed!(BUNDLE_JS_DIR);
    rerun_if_changed!(PREBUILD_DICT_PATH);
    rerun_if_changed!("Cargo.toml");
    println!("cargo:rerun-if-env-changed=LEXE_UPDATE_DICT");

    let out_dir = env::var("OUT_DIR").unwrap();

    generate_bytecode_cache(&out_dir)?;

    Ok(())
}

/// Bake the same immutable startup scripts into every VM in this build.
/// Their bytecode is independent of the user's environment and heap.
fn generate_startup_snapshot(out_dir: &str, ctx: &Context) -> StdResult<(), Box<dyn Error>> {
    use rquickjs::qjs;
    use std::ffi::CString;

    let mut data = b"LXSTART\x01".to_vec();
    data.extend_from_slice(&0u32.to_le_bytes());
    for path in ["src/global_properties.js", "src/rejections.js"] {
        rerun_if_changed!(path);
        let source = CString::new(fs::read(path)?)?;
        let script = ctx.with(|ctx| unsafe {
            let raw = ctx.as_raw().as_ptr();
            let flags = qjs::JS_EVAL_TYPE_GLOBAL
                | qjs::JS_EVAL_FLAG_STRICT
                | qjs::JS_EVAL_FLAG_COMPILE_ONLY;
            let compiled = qjs::JS_Eval(
                raw,
                source.as_ptr(),
                source.as_bytes().len() as qjs::size_t,
                c"eval_script".as_ptr(),
                flags as i32,
            );
            if qjs::JS_IsException(compiled) {
                return Err(format!("Error compiling {path}: {:?}", ctx.catch()));
            }
            let mut len = 0;
            let ptr =
                qjs::JS_WriteObject(raw, &mut len, compiled, qjs::JS_WRITE_OBJ_BYTECODE as i32);
            qjs::JS_FreeValue(raw, compiled);
            if ptr.is_null() {
                return Err(format!("Error serializing {path}: {:?}", ctx.catch()));
            }
            let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            qjs::js_free(raw, ptr.cast());
            Ok(bytes)
        })?;
        if data.len() == 12 {
            data[8..].copy_from_slice(&u32::try_from(script.len())?.to_le_bytes());
        }
        data.extend_from_slice(&script);
    }
    fs::write(Path::new(out_dir).join("snapshot.blob"), data)?;
    Ok(())
}

fn generate_bytecode_cache(out_dir: &str) -> StdResult<(), Box<dyn Error>> {
    let resolver = (DummyResolver,);
    let loader = (DummyLoader,);

    let rt = Runtime::new()?;
    rt.set_loader(resolver, loader);
    let ctx = Context::full(&rt)?;

    generate_startup_snapshot(out_dir, &ctx)?;
    let bytecode_cache_path = Path::new(&out_dir).join("bytecode_cache.rs");
    let mut bytecode_cache_file = BufWriter::new(File::create(bytecode_cache_path)?);

    let mut ph_map = phf_codegen::Map::<String>::new();
    let mut lbt_filenames = vec![];
    let mut total_bytes: usize = 0;

    fs::write("../VERSION", env!("CARGO_PKG_VERSION")).expect("Unable to write VERSION file");

    ctx.with(|ctx| {
        for dir_ent in WalkDir::new(BUNDLE_JS_DIR).into_iter().flatten() {
            let path = dir_ent.path();

            let path = path.strip_prefix(BUNDLE_JS_DIR)?.to_owned();

            let path_str = path.to_string_lossy().to_string();

            if path_str.starts_with("__tests__") || path.extension().unwrap_or_default() != "js" {
                continue;
            }

            let source = fs::read_to_string(dir_ent.path())
                .unwrap_or_else(|_| panic!("Unable to load: {}", dir_ent.path().to_string_lossy()));

            let module_name = if !path_str.starts_with("lexe-") {
                path.with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/")
                    .replace("@lexe/", "lexe:")
            } else {
                path.to_string_lossy().to_string().replace('\\', "/")
            };

            info!("Compiling module: {}", module_name);

            let lbt_path = PathBuf::from(&out_dir).join(path.with_extension(BYTECODE_EXT));
            let lbt_filename = lbt_path.to_string_lossy().to_string().replace('\\', "/");
            lbt_filenames.push(lbt_filename.clone());
            let bytes = {
                {
                    let module = Module::declare(ctx.clone(), module_name.clone(), source)?;
                    module.write(WriteOptions::default())
                }
            }
            .catch(&ctx)
            .map_err(|err| match err {
                CaughtError::Error(error) => error.to_string(),
                CaughtError::Exception(ex) => ex.to_string(),
                CaughtError::Value(value) => format!("{:?}", value),
            })?;

            total_bytes += bytes.len();

            fs::create_dir_all(lbt_path.parent().unwrap())?;
            if cfg!(feature = "uncompressed") {
                let uncompressed = add_bytecode_header(bytes, None);
                fs::write(&lbt_path, uncompressed)?;
            } else {
                fs::write(&lbt_path, bytes)?;
            }

            info!("Done!");

            ph_map.entry(module_name, format!("include_bytes!(\"{}\")", lbt_filename));
        }

        StdResult::<_, Box<dyn Error>>::Ok(())
    })?;

    write!(
        &mut bytecode_cache_file,
        "// @generated by build.rs\n\npub static BYTECODE_CACHE: phf::Map<&'static str, &[u8]> = {}",
        ph_map.build()
    )?;
    writeln!(&mut bytecode_cache_file, ";")?;
    bytecode_cache_file.flush()?;

    info!(
        "\n===============================\nUncompressed bytecode size: {}\n===============================",
        human_file_size(total_bytes)
    );

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let prebuild_dict_path = manifest_dir.join(PREBUILD_DICT_PATH);
    let update_dict = env::var("LEXE_UPDATE_DICT").as_deref() == Ok("1");

    if update_dict {
        if let Some(parent) = prebuild_dict_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let dict_str = prebuild_dict_path.to_string_lossy().to_string();
        generate_compression_dictionary(&dict_str, &lbt_filenames)?;
    }

    if !cfg!(feature = "uncompressed") {
        let dict_str = prebuild_dict_path.to_string_lossy().to_string();
        total_bytes = compress_bytecode(&dict_str, lbt_filenames)?;

        info!(
            "\n===============================\nCompressed bytecode size: {}\n===============================",
            human_file_size(total_bytes)
        );
    }
    Ok(())
}

fn compress_bytecode(dictionary_path: &str, source_files: Vec<String>) -> io::Result<usize> {
    let use_dictionary = fs::metadata(dictionary_path)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false);
    let mut total_size = 0;
    let tmp_dir = env::temp_dir();

    for filename in source_files {
        info!("Compressing {}...", filename);

        let tmp_filename = tmp_dir
            .join(uuid::Uuid::new_v4().to_string())
            .to_string_lossy()
            .to_string();

        fs::copy(&filename, &tmp_filename)?;

        let uncompressed_file_size = PathBuf::from(&filename).metadata()?.len() as u32;

        let mut command = Command::new("zstd");
        command.args(["--ultra", "-22", "-f"]);
        if use_dictionary {
            command.args(["-D", dictionary_path]);
        }
        let output = command.args([&tmp_filename, "-o", &filename]).output()?;

        let _ = fs::remove_file(&tmp_filename);

        if !output.status.success() {
            return Err(io::Error::other(format!(
                "Failed to compress file {}: {}",
                filename,
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        let bytes = fs::read(&filename)?;
        let compressed = add_bytecode_header(bytes, Some(uncompressed_file_size));
        fs::write(&filename, compressed)?;

        let compressed_file_size = PathBuf::from(&filename).metadata().unwrap().len() as usize;

        total_size += compressed_file_size;
    }

    Ok(total_size)
}

fn generate_compression_dictionary(
    dictionary_path: &str,
    source_files: &[String],
) -> Result<(), io::Error> {
    info!("Generating compression dictionary...");
    let file_count = source_files.len();
    if file_count < 5 {
        info!("Too few samples for dictionary training, falling back to plain zstd compression");
        fs::write(dictionary_path, [])?;
        return Ok(());
    }
    let mut dictionary_filenames = source_files.to_owned();
    let mut dictionary_file_set: HashSet<String> = HashSet::from_iter(dictionary_filenames.clone());
    let mut cmd = Command::new("zstd");
    cmd.args([
        "--train",
        "--train-fastcover=steps=60",
        "--maxdict=40K",
        "-o",
        dictionary_path,
    ]);
    if file_count < 5 {
        dictionary_file_set.retain(|file_path| {
            let metadata = fs::metadata(file_path).unwrap();
            let file_size = metadata.len();
            file_size >= 1024 // 1 kilobyte = 1024 bytes
        });
        cmd.arg("-B1K");
        dictionary_filenames = dictionary_file_set.into_iter().collect();
    }
    if dictionary_filenames.len() < 5 {
        info!("Not enough eligible samples after filtering, skipping dictionary training");
        fs::write(dictionary_path, [])?;
        return Ok(());
    }

    // To avoid cmd being too long to execute
    let out_dir = env::var("OUT_DIR").unwrap();
    let short_source_files: Vec<_> = source_files
        .iter()
        .map(|i| {
            Path::new(i)
                .strip_prefix(&out_dir)
                .unwrap()
                .to_string_lossy()
                .to_string()
        })
        .collect();
    let mut cmd = cmd.current_dir(out_dir).args(short_source_files).spawn()?;
    let exit_status = cmd.wait()?;
    if !exit_status.success() {
        return Err(io::Error::other(
            "Failed to generate compression dictionary",
        ));
    };
    Ok(())
}
