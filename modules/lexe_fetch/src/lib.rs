// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
pub use self::security::{get_allow_list, get_deny_list, set_allow_list, set_deny_list};
use self::{form_data::FormData, headers::Headers, request::Request, response::Response};
use lexe_utils::{
    class::{enumerable_members, enumerable_members_except, CustomInspectExtension, Enumerable},
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{prelude::Func, Class, Ctx, Result, Value};

pub(crate) mod body_helpers;
mod cache;
pub mod fetch;
pub mod form_data;
pub mod headers;
pub mod integrity;
pub mod request;
pub mod response;
mod security;
pub mod utils;

const MIME_TYPE_FORM_URLENCODED: &str = "application/x-www-form-urlencoded;charset=UTF-8";
const MIME_TYPE_TEXT: &str = "text/plain;charset=UTF-8";
const MIME_TYPE_JSON: &str = "application/json";
const MIME_TYPE_FORM_DATA: &str = "multipart/form-data; boundary=";

/// An internal, immutable capability used by consumers that need to verify a
/// native `Response` brand without trusting the mutable JS `Response`
/// constructor or prototype chain.
pub const RESPONSE_BRAND_CHECK_KEY: &str = "\0lexe:has_native_response_brand";

fn has_native_response_brand<'js>(value: Value<'js>) -> bool {
    Class::<Response>::from_value(&value).is_ok()
}

/// Install only in isolates that explicitly enable the experimental API.
pub fn install_event_source(ctx: &Ctx<'_>) -> Result<()> {
    ctx.eval(include_str!("event_source.js"))
}

pub fn init(ctx: &Ctx) -> Result<()> {
    let globals = ctx.globals();

    BasePrimordials::init(ctx)?;

    fetch::init(None, &globals)?;
    cache::init_cache_api(ctx, &globals)?;

    Class::<FormData>::define(&globals)?;

    Class::<Request>::define(&globals)?;
    Class::<Response>::define(&globals)?;
    Class::<Headers>::define_with_custom_inspect(&globals)?;
    Headers::init_iteration(ctx)?;
    for name in ["FormData", "Request", "Response", "Headers"] {
        let ctor: rquickjs::Object = globals.get(name)?;
        let proto: rquickjs::Object = ctor.get("prototype")?;
        if name == "Request" {
            // Agent is a Lexe transport option, outside the Web IDL attributes.
            enumerable_members_except(&proto, &["agent"])?;
            proto.prop(
                "attribute",
                rquickjs::object::Property::from(rquickjs::Undefined).enumerable(),
            )?;
        } else {
            enumerable_members(&proto)?;
        }
        if name == "Response" {
            for method in ["error", "json", "redirect"] {
                ctor.prop(method, Enumerable)?;
            }
        }
    }
    // rquickjs constructors also accept ordinary calls. Preserve the
    // construction path and new.target, but enforce the Web IDL call rule.
    ctx.eval::<(), _>(
        r#"(() => {
        for (const name of ["Request", "Response"]) {
            const ctor = globalThis[name];
            const strict = new Proxy(ctor, {
                apply() { throw new TypeError(name + " constructor requires new"); }
            });
            ctor.prototype.constructor = strict;
            globalThis[name] = strict;
        }
    })()"#,
    )?;
    globals.prop(
        RESPONSE_BRAND_CHECK_KEY,
        Func::from(has_native_response_brand),
    )?;

    Ok(())
}
