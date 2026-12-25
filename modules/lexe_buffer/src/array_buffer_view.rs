// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::ptr::NonNull;

use rquickjs::{qjs, Ctx, Error, FromJs, IntoJs, Result, Value};

use crate::Buffer;
use lexe_utils::primordials::{BasePrimordials, Primordial};

pub struct ArrayBufferView<'js> {
    value: Value<'js>,
}

impl<'js> IntoJs<'js> for ArrayBufferView<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.value)
    }
}

impl<'js> FromJs<'js> for ArrayBufferView<'js> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let raw = value.as_raw();
        let is_buffer = unsafe {
            qjs::JS_IsArrayBuffer(raw)
                || qjs::JS_IsSharedArrayBuffer(raw)
                || qjs::JS_IsDataView(raw)
                || qjs::JS_GetTypedArrayType(raw) >= 0
        };
        if !is_buffer {
            return Err(Error::new_from_js(value.type_name(), "ArrayBufferView"));
        }
        Ok(Self { value })
    }
}

impl<'js> ArrayBufferView<'js> {
    // A transfer or resize can invalidate an earlier pointer while an async
    // operation yields. Keep the JS value rooted and borrow on demand.
    fn range(&self) -> Option<(NonNull<u8>, usize)> {
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        if !unsafe { qjs::JS_GetBufferRange(self.value.as_raw(), &mut data, &mut len) } {
            return None;
        }
        let ptr = if len == 0 {
            NonNull::dangling()
        } else {
            NonNull::new(data)?
        };
        Some((ptr, len))
    }

    pub fn from_buffer(ctx: &Ctx<'js>, buffer: Buffer) -> Result<Self> {
        let value = buffer.into_js(ctx)?;
        Self::from_js(ctx, value)
    }

    /// Whether this is an actual view, rather than its bare backing store.
    pub fn is_view(&self) -> bool {
        let raw = self.value.as_raw();
        unsafe { qjs::JS_IsDataView(raw) || qjs::JS_GetTypedArrayType(raw) >= 0 }
    }

    /// Describe empty inputs without executing a user-defined constructor getter.
    pub fn class_name(&self) -> Result<String> {
        let ctx = self.value.ctx();
        if crate::buffer::is_buffer(ctx.clone(), self.value.clone())? {
            return Ok("Buffer".into());
        }
        if unsafe { qjs::JS_IsDataView(self.value.as_raw()) } {
            return Ok("DataView".into());
        }
        BasePrimordials::get(ctx)?
            .typed_array_get_tag
            .call((rquickjs::function::This(self.value.clone()),))
    }

    pub fn as_value(&self) -> &Value<'js> {
        &self.value
    }

    pub fn len(&self) -> usize {
        self.range().map_or(0, |(_, len)| len)
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        self.range()
            .map(|(ptr, len)| unsafe { std::slice::from_raw_parts(ptr.as_ptr(), len) })
    }

    /// Mutable buffer for the view.
    ///
    /// # Safety
    /// This is only safe if you have a lock on the runtime.
    /// Do not pass it directly to other threads.
    pub fn as_bytes_mut(&mut self) -> Option<&mut [u8]> {
        self.range()
            .map(|(ptr, len)| unsafe { std::slice::from_raw_parts_mut(ptr.as_ptr(), len) })
    }
}
