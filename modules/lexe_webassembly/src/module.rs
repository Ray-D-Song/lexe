// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! `WebAssembly.Module`: compile-time validation, binary metadata extraction,
//! the native `Module` class, and `Module.imports`/`exports`/`customSections`.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use rquickjs::{
    atom::PredefinedAtom, class::Trace, Array, ArrayBuffer, Class, Ctx, Object, Result, Value,
};

use crate::host_state::HostState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternKind {
    Function,
    Table,
    Memory,
    Global,
    Tag,
}

impl ExternKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExternKind::Function => "function",
            ExternKind::Table => "table",
            ExternKind::Memory => "memory",
            ExternKind::Global => "global",
            ExternKind::Tag => "tag",
        }
    }
}

/// Full WebAssembly value type extracted from the binary type section,
/// including `V128` so JS/Wasm boundary checks throw `TypeError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    FuncRef,
    ExternRef,
}

impl ModuleValType {
    pub fn descriptor(self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::V128 => "v128",
            Self::FuncRef => "anyfunc",
            Self::ExternRef => "externref",
        }
    }

    pub fn to_wasmz_kind(self) -> Option<wasmz::ValKind> {
        match self {
            Self::I32 => Some(wasmz::ValKind::I32),
            Self::I64 => Some(wasmz::ValKind::I64),
            Self::F32 => Some(wasmz::ValKind::F32),
            Self::F64 => Some(wasmz::ValKind::F64),
            Self::FuncRef => Some(wasmz::ValKind::FuncRef),
            Self::ExternRef => Some(wasmz::ValKind::ExternRef),
            Self::V128 => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FuncSigMeta {
    pub params: Vec<ModuleValType>,
    pub results: Vec<ModuleValType>,
}

#[derive(Debug, Clone)]
pub struct ImportDescriptor {
    pub module: String,
    pub name: String,
    pub kind: ExternKind,
    pub global_type: Option<(ModuleValType, bool)>,
    pub func_sig: Option<FuncSigMeta>,
}

#[derive(Debug, Clone)]
pub struct ExportDescriptor {
    pub name: String,
    pub kind: ExternKind,
    pub index: u32,
    pub func_sig: Option<FuncSigMeta>,
    pub table_elem: Option<ModuleValType>,
    pub global_type: Option<(ModuleValType, bool)>,
}

#[derive(Debug, Default)]
pub struct ModuleMetadata {
    pub imports: Vec<ImportDescriptor>,
    pub exports: Vec<ExportDescriptor>,
    pub custom_sections: Vec<(String, Vec<u8>)>,
    pub imported_func_count: u32,
    func_sigs: Vec<FuncSigMeta>,
    tag_sigs: Vec<FuncSigMeta>,
    table_elems: Vec<ModuleValType>,
    global_types: Vec<(ModuleValType, bool)>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_byte(&mut self) -> std::result::Result<u8, String> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "unexpected end of wasm binary".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn read_slice(&mut self, len: usize) -> std::result::Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "wasm binary offset overflow".to_string())?;
        if end > self.bytes.len() {
            return Err("unexpected end of wasm binary".to_string());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> std::result::Result<u32, String> {
        let mut result = 0u32;
        let mut shift = 0u32;
        loop {
            let b = self.read_byte()?;
            result |= ((b & 0x7f) as u32) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift >= 35 {
                return Err("invalid leb128 u32".to_string());
            }
        }
    }

    fn skip_leb(&mut self) -> std::result::Result<(), String> {
        for _ in 0..10 {
            if self.read_byte()? & 0x80 == 0 {
                return Ok(());
            }
        }
        Err("invalid leb128".to_string())
    }

    fn read_name(&mut self) -> std::result::Result<String, String> {
        let len = self.read_u32()? as usize;
        let slice = self.read_slice(len)?;
        std::str::from_utf8(slice)
            .map(|s| s.to_string())
            .map_err(|_| "invalid utf-8 name in wasm binary".to_string())
    }

    fn read_val_type(&mut self) -> std::result::Result<ModuleValType, String> {
        match self.read_byte()? {
            0x7f => Ok(ModuleValType::I32),
            0x7e => Ok(ModuleValType::I64),
            0x7d => Ok(ModuleValType::F32),
            0x7c => Ok(ModuleValType::F64),
            0x7b => Ok(ModuleValType::V128),
            0x70 => Ok(ModuleValType::FuncRef),
            0x6f => Ok(ModuleValType::ExternRef),
            0x63 | 0x64 => {
                // Typed ref (ref null? heaptype): heaptype is s33 (negative = abstract, >=0 = type idx).
                let first = self.read_byte()?;
                if first & 0x80 != 0 {
                    // Multi-byte heaptype (type index) -> treat as FuncRef
                    while self.read_byte()? & 0x80 != 0 {}
                    Ok(ModuleValType::FuncRef)
                } else if first == 0x6f || first == 0x72 {
                    Ok(ModuleValType::ExternRef)
                } else {
                    Ok(ModuleValType::FuncRef)
                }
            },
            // Abstract heap types used directly as reftype/valtype (GC / function-references)
            0x72 => Ok(ModuleValType::ExternRef),
            _ => Ok(ModuleValType::FuncRef),
        }
    }

    fn skip_limits(&mut self) -> std::result::Result<(), String> {
        let flags = self.read_byte()?;
        // min (u32 or u64 for memory64/table64)
        self.skip_leb()?;
        if flags & 0x01 != 0 {
            // max
            self.skip_leb()?;
        }
        Ok(())
    }

    fn skip_const_expr(&mut self) -> std::result::Result<(), String> {
        loop {
            match self.read_byte()? {
                0x0b => return Ok(()),
                0x41 | 0x42 | 0x23 | 0xd2 => self.skip_leb()?,
                0x43 => {
                    self.read_slice(4)?;
                },
                0x44 => {
                    self.read_slice(8)?;
                },
                0xd0 => {
                    // ref.null heaptype
                    self.skip_leb()?;
                },
                0xfd => {
                    // v128.const (0x0c) + 16 bytes
                    let sub = self.read_u32()?;
                    if sub == 0x0c {
                        self.read_slice(16)?;
                    }
                },
                0xfb => {
                    // GC const instructions (struct.new, array.new, etc.)
                    let sub = self.read_u32()?;
                    match sub {
                        0..=1 | 6..=7 => self.skip_leb()?,
                        8 => {
                            self.skip_leb()?;
                            self.skip_leb()?;
                        },
                        _ => {},
                    }
                },
                // Extended const ops (i32/i64 add/sub/mul) take no immediates
                0x6a..=0x6c | 0x7c..=0x7e => {},
                _ => {},
            }
        }
    }

    fn read_func_type(&mut self) -> std::result::Result<FuncSigMeta, String> {
        let param_count = self.read_u32()? as usize;
        let mut params = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            params.push(self.read_val_type()?);
        }
        let result_count = self.read_u32()? as usize;
        let mut results = Vec::with_capacity(result_count);
        for _ in 0..result_count {
            results.push(self.read_val_type()?);
        }
        Ok(FuncSigMeta { params, results })
    }

    fn skip_storage_type(&mut self) -> std::result::Result<(), String> {
        let b = self.read_byte()?;
        match b {
            0x78 | 0x77 => Ok(()), // i8, i16 packed types
            0x63 | 0x64 => self.skip_leb(),
            _ => Ok(()),
        }
    }

    fn parse_composite_type(
        &mut self,
        tag: u8,
    ) -> std::result::Result<Option<FuncSigMeta>, String> {
        match tag {
            0x60 => Ok(Some(self.read_func_type()?)),
            0x5f => {
                // struct
                let count = self.read_u32()?;
                for _ in 0..count {
                    self.skip_storage_type()?;
                    self.read_byte()?; // mutability
                }
                Ok(None)
            },
            0x5e => {
                // array
                self.skip_storage_type()?;
                self.read_byte()?; // mutability
                Ok(None)
            },
            _ => Err(format!("unsupported composite type tag: 0x{tag:02x}")),
        }
    }

    fn parse_sub_type(&mut self) -> std::result::Result<Option<FuncSigMeta>, String> {
        let tag = self.read_byte()?;
        match tag {
            0x4f | 0x50 => {
                let super_count = self.read_u32()?;
                for _ in 0..super_count {
                    self.skip_leb()?;
                }
                let comp = self.read_byte()?;
                self.parse_composite_type(comp)
            },
            _ => self.parse_composite_type(tag),
        }
    }
}

fn extract_module_metadata(bytes: &[u8]) -> std::result::Result<ModuleMetadata, String> {
    let mut reader = Reader::new(bytes);
    if reader.read_slice(4)? != b"\0asm" {
        return Err("invalid wasm magic header".to_string());
    }
    if reader.read_slice(4)? != [1, 0, 0, 0] {
        return Err("unsupported wasm binary version".to_string());
    }

    let mut metadata = ModuleMetadata::default();
    let mut type_sigs: HashMap<usize, FuncSigMeta> = HashMap::new();
    let mut next_type_idx = 0usize;

    while !reader.is_empty() {
        let section_id = reader.read_byte()?;
        let section_len = reader.read_u32()? as usize;
        let payload = reader.read_slice(section_len)?;
        let mut sec = Reader::new(payload);

        match section_id {
            0 => {
                // CustomSection
                let name = sec.read_name()?;
                metadata
                    .custom_sections
                    .push((name, sec.remaining().to_vec()));
            },
            1 => {
                // TypeSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let peek = *sec
                        .remaining()
                        .first()
                        .ok_or_else(|| "unexpected end of type section".to_string())?;
                    if peek == 0x4e {
                        sec.read_byte()?;
                        let rec_count = sec.read_u32()?;
                        for _ in 0..rec_count {
                            if let Some(sig) = sec.parse_sub_type()? {
                                type_sigs.insert(next_type_idx, sig);
                            }
                            next_type_idx += 1;
                        }
                    } else {
                        if let Some(sig) = sec.parse_sub_type()? {
                            type_sigs.insert(next_type_idx, sig);
                        }
                        next_type_idx += 1;
                    }
                }
            },
            2 => {
                // ImportSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let module = sec.read_name()?;
                    let name = sec.read_name()?;
                    let mut func_sig = None;
                    let mut global_type = None;
                    let kind = match sec.read_byte()? {
                        0x00 => {
                            let type_idx = sec.read_u32()? as usize;
                            let sig = type_sigs.get(&type_idx).cloned().unwrap_or_default();
                            metadata.func_sigs.push(sig.clone());
                            metadata.imported_func_count += 1;
                            func_sig = Some(sig);
                            ExternKind::Function
                        },
                        0x01 => {
                            let elem = sec.read_val_type()?;
                            sec.skip_limits()?;
                            metadata.table_elems.push(elem);
                            ExternKind::Table
                        },
                        0x02 => {
                            sec.skip_limits()?;
                            ExternKind::Memory
                        },
                        0x03 => {
                            let val_ty = sec.read_val_type()?;
                            let mutable = sec.read_byte()? != 0;
                            global_type = Some((val_ty, mutable));
                            metadata.global_types.push((val_ty, mutable));
                            ExternKind::Global
                        },
                        0x04 => {
                            sec.read_byte()?; // attribute
                            let index = sec.read_u32()? as usize;
                            let sig = type_sigs
                                .get(&index)
                                .ok_or("missing tag signature")?
                                .clone();
                            metadata.tag_sigs.push(sig.clone());
                            func_sig = Some(sig);
                            ExternKind::Tag
                        },
                        other => return Err(format!("unknown import kind: 0x{other:02x}")),
                    };
                    metadata.imports.push(ImportDescriptor {
                        module,
                        name,
                        kind,
                        global_type,
                        func_sig,
                    });
                }
            },
            3 => {
                // FunctionSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let type_idx = sec.read_u32()? as usize;
                    let sig = type_sigs.get(&type_idx).cloned().unwrap_or_default();
                    metadata.func_sigs.push(sig);
                }
            },
            4 => {
                // TableSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let has_expr = if sec.remaining().starts_with(&[0x40, 0x00]) {
                        sec.read_slice(2)?;
                        true
                    } else {
                        false
                    };
                    let elem = sec.read_val_type()?;
                    sec.skip_limits()?;
                    if has_expr {
                        sec.skip_const_expr()?;
                    }
                    metadata.table_elems.push(elem);
                }
            },
            13 => {
                // Tag indexes are independent from the function index space.
                for _ in 0..sec.read_u32()? {
                    sec.read_byte()?; // attribute
                    let index = sec.read_u32()? as usize;
                    metadata.tag_sigs.push(
                        type_sigs
                            .get(&index)
                            .ok_or("missing tag signature")?
                            .clone(),
                    );
                }
            },
            6 => {
                // GlobalSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let val_ty = sec.read_val_type()?;
                    let mutable = sec.read_byte()? != 0;
                    sec.skip_const_expr()?;
                    metadata.global_types.push((val_ty, mutable));
                }
            },
            7 => {
                // ExportSection
                let count = sec.read_u32()?;
                for _ in 0..count {
                    let name = sec.read_name()?;
                    let kind_byte = sec.read_byte()?;
                    let index = sec.read_u32()?;
                    let (kind, func_sig, table_elem, global_type) = match kind_byte {
                        0x00 => (
                            ExternKind::Function,
                            metadata.func_sigs.get(index as usize).cloned(),
                            None,
                            None,
                        ),
                        0x01 => (
                            ExternKind::Table,
                            None,
                            metadata.table_elems.get(index as usize).copied(),
                            None,
                        ),
                        0x02 => (ExternKind::Memory, None, None, None),
                        0x03 => (
                            ExternKind::Global,
                            None,
                            None,
                            metadata.global_types.get(index as usize).copied(),
                        ),
                        0x04 => (
                            ExternKind::Tag,
                            metadata.tag_sigs.get(index as usize).cloned(),
                            None,
                            None,
                        ),
                        other => return Err(format!("unknown export kind: 0x{other:02x}")),
                    };
                    metadata.exports.push(ExportDescriptor {
                        name,
                        kind,
                        index,
                        func_sig,
                        table_elem,
                        global_type,
                    });
                }
            },
            _ => {},
        }
    }
    Ok(metadata)
}

#[derive(rquickjs::JsLifetime)]
#[rquickjs::class(rename = "Module")]
pub struct WasmModule {
    pub(crate) inner: Rc<wasmz::Module>,
    pub(crate) bytes: Arc<Vec<u8>>,
    pub(crate) metadata: Arc<ModuleMetadata>,
}

impl<'js> Trace<'js> for WasmModule {
    fn trace<'a>(&self, _tracer: rquickjs::class::Tracer<'a, 'js>) {}
}

pub fn compile_module<'js>(
    ctx: &Ctx<'js>,
    host: &HostState,
    source: &Value<'js>,
) -> Result<WasmModule> {
    let bytes = crate::buffer_source::extract_buffer_source(ctx, host, source)?;
    compile_bytes(ctx, host, bytes)
}

pub(crate) fn compile_bytes(ctx: &Ctx<'_>, host: &HostState, bytes: Vec<u8>) -> Result<WasmModule> {
    let realm = crate::realm::realm(ctx)?;
    // wasmz validates in Module::compile. A separate validate call would
    // compile and discard an identical module before this one.
    let inner = wasmz::Module::compile(&realm.engine, &bytes).map_err(|err| {
        let message = err.to_string();
        // Wasmz's constant expression evaluator handles scalar and
        // reference globals but cannot initialize a SIMD global.
        if message.ends_with("UnsupportedGlobalType") {
            host.throw_compile_error(
                ctx,
                format!("{message} (SIMD unsupported for global initializers)"),
            )
        } else {
            host.throw_compile_error(ctx, message)
        }
    })?;
    let metadata = extract_module_metadata(&bytes)
        .map_err(|message| host.throw_compile_error(ctx, message))?;
    Ok(WasmModule {
        inner: Rc::new(inner),
        bytes: Arc::new(bytes),
        metadata: Arc::new(metadata),
    })
}

pub fn validate_bytes<'js>(ctx: &Ctx<'js>, host: &HostState, source: &Value<'js>) -> Result<bool> {
    let bytes = crate::buffer_source::extract_buffer_source(ctx, host, source)?;
    let Ok(realm) = crate::realm::realm(ctx) else {
        return Ok(wasmz::validate(&bytes).is_ok());
    };
    Ok(realm.engine.validate(&bytes).is_ok())
}

fn descriptor_object<'js>(
    ctx: &Ctx<'js>,
    module: Option<&str>,
    name: &str,
    kind: ExternKind,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    if let Some(module) = module {
        obj.set("module", module)?;
    }
    obj.set("name", name)?;
    obj.set("kind", kind.as_str())?;
    Ok(obj)
}

fn require_module<'js>(
    ctx: &Ctx<'js>,
    host: &HostState,
    value: &Value<'js>,
) -> Result<Class<'js, WasmModule>> {
    Class::<WasmModule>::from_value(value)
        .map_err(|_| host.throw_type_error(ctx, "expected a WebAssembly.Module"))
}

#[rquickjs::methods]
impl WasmModule {
    #[qjs(constructor)]
    pub fn new<'js>(ctx: Ctx<'js>, source: Value<'js>) -> Result<Self> {
        let host = crate::realm::realm(&ctx)?.state.clone();
        compile_module(&ctx, &host, &source)
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        "WebAssembly.Module"
    }

    #[qjs(static)]
    pub fn imports<'js>(ctx: Ctx<'js>, module: Value<'js>) -> Result<Array<'js>> {
        let host = crate::realm::realm(&ctx)?.state.clone();
        let class = require_module(&ctx, &host, &module)?;
        let borrow = class.borrow();
        let array = Array::new(ctx.clone())?;
        for (idx, import) in borrow.metadata.imports.iter().enumerate() {
            let descriptor =
                descriptor_object(&ctx, Some(&import.module), &import.name, import.kind)?;
            array.set(idx, descriptor)?;
        }
        Ok(array)
    }

    #[qjs(static)]
    pub fn exports<'js>(ctx: Ctx<'js>, module: Value<'js>) -> Result<Array<'js>> {
        let host = crate::realm::realm(&ctx)?.state.clone();
        let class = require_module(&ctx, &host, &module)?;
        let borrow = class.borrow();
        let array = Array::new(ctx.clone())?;
        for (idx, export) in borrow.metadata.exports.iter().enumerate() {
            let descriptor = descriptor_object(&ctx, None, &export.name, export.kind)?;
            array.set(idx, descriptor)?;
        }
        Ok(array)
    }

    #[qjs(rename = "customSections", static)]
    pub fn custom_sections<'js>(
        ctx: Ctx<'js>,
        module: Value<'js>,
        name: String,
    ) -> Result<Array<'js>> {
        let host = crate::realm::realm(&ctx)?.state.clone();
        let class = require_module(&ctx, &host, &module)?;
        let borrow = class.borrow();
        let array = Array::new(ctx.clone())?;
        let mut idx = 0usize;
        for (section_name, data) in borrow.metadata.custom_sections.iter() {
            if section_name == &name {
                let buffer = ArrayBuffer::new_copy(ctx.clone(), data)?;
                array.set(idx, buffer)?;
                idx += 1;
            }
        }
        Ok(array)
    }
}

pub fn wrap_module<'js>(ctx: &Ctx<'js>, module: WasmModule) -> Result<Class<'js, WasmModule>> {
    Class::instance(ctx.clone(), module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lexe_test::test_sync_with;
    use rquickjs::IntoJs;

    const ADD_WAT: &str = r#"
        (module
            (import "env" "log" (func $log (param i32)))
            (memory (export "memory") 1)
            (func (export "add") (param i32 i32) (result i32)
                local.get 0
                local.get 1
                i32.add)
            (export "unused" (func $log))
        )
    "#;

    #[tokio::test]
    async fn imports_and_exports_preserve_binary_order() {
        test_sync_with(|ctx| {
            let namespace = rquickjs::Object::new(ctx.clone())?;
            let errors = crate::errors::install(&ctx, &namespace)?;
            let realm = crate::realm::install(&ctx, errors)?;
            let bytes = wat::parse_str(ADD_WAT).unwrap();
            let inner = wasmz::Module::compile(&realm.engine, &bytes).unwrap();
            let metadata = extract_module_metadata(&bytes).unwrap();
            let module = WasmModule {
                inner: Rc::new(inner),
                bytes: Arc::new(bytes),
                metadata: Arc::new(metadata),
            };
            let class = Class::instance(ctx.clone(), module)?;
            let value: Value = class.clone().into_js(&ctx)?;

            let imports = WasmModule::imports(ctx.clone(), value.clone())?;
            assert_eq!(imports.len(), 1);
            let first: Object = imports.get(0)?;
            let module_name: String = first.get("module")?;
            assert_eq!(module_name, "env");

            let exports = WasmModule::exports(ctx.clone(), value)?;
            assert_eq!(exports.len(), 3);
            let e0: Object = exports.get(0)?;
            let name0: String = e0.get("name")?;
            assert_eq!(name0, "memory");
            Ok(())
        })
        .await;
    }
}
