// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]
use std::{cell::RefCell, rc::Rc};

use lexe_utils::string::UsvString;
use rquickjs::{
    atom::PredefinedAtom, class::Trace, function::Opt, Class, Ctx, FromJs, IntoJs, Null, Result,
    Value,
};
use url::{quirks, Url};

use super::{
    convert_trailing_space, throw_coded, throw_invalid_url, url_search_params::URLSearchParams,
    CodedError,
};

/// Naively checks for hostname delimiter, a colon ":", that's *probably* not
/// part of an IPv6 address
///
/// # Arguments
///
/// * `hostname` - The hostname.
///
/// # Returns
///
/// Returns whether the hostname contains a colon that's not followed by a
/// closing square bracket.
fn has_colon_delimiter(hostname: &str) -> bool {
    if let Some(last_colon_index) = hostname.rfind(':') {
        // Check if there's any closing bracket after the last colon
        !hostname[last_colon_index..].contains(']')
    } else {
        false
    }
}

/// Represents a JavaScript
/// [`URL`](https://developer.mozilla.org/en-US/docs/Web/API/URL/URL) as defined
/// by the [WHATWG URL standard](https://url.spec.whatwg.org/) in the JavaScript
/// context.
///
/// # Examples
///
/// ```rust,ignore
/// // This is JavaScript
/// const url = new URL("https://url.spec.whatwg.org/");
/// console.log(url.href);
/// ```
#[derive(Clone, Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct URL<'js> {
    // URL and URLSearchParams work together to manipulate URLs, so using a
    // reference counter (Rc) allows them to have shared ownership of the
    // undering Url, and a RefCell allows interior mutability.
    #[qjs(skip_trace)]
    url: Rc<RefCell<Url>>,
    search_params: Class<'js, URLSearchParams>,
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> URL<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, input: Opt<Value<'js>>, base: Opt<Value<'js>>) -> Result<Self> {
        match Self::parse_url_parts(&ctx, input, base)? {
            Ok(url) => Self::from_url(ctx, url),
            Err(invalid_input) => Err(throw_invalid_url(&ctx, &invalid_input)),
        }
    }

    //
    // Properties
    //

    #[qjs(get)]
    pub fn hash(&self) -> String {
        quirks::hash(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "hash")]
    pub fn set_hash(&mut self, hash: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        quirks::set_hash(&mut self.url.borrow_mut(), hash.as_str());
        hash.0
    }

    #[qjs(get)]
    pub fn host(&self) -> String {
        quirks::host(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "host")]
    pub fn set_host(&mut self, host: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        let _ = quirks::set_host(&mut self.url.borrow_mut(), host.as_str());
        host.0
    }

    #[qjs(get)]
    pub fn hostname(&self) -> String {
        quirks::hostname(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "hostname")]
    pub fn set_hostname(&mut self, hostname: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        // TODO: This should be fixed in Url
        if !has_colon_delimiter(hostname.as_str()) {
            let _ = quirks::set_hostname(&mut self.url.borrow_mut(), hostname.as_str());
        }
        hostname.0
    }

    #[qjs(get)]
    pub fn href(&self) -> String {
        quirks::href(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "href")]
    pub fn set_href(&mut self, ctx: Ctx<'js>, href: UsvString) -> Result<String> {
        self.search_params.borrow().changed();
        if quirks::set_href(&mut self.url.borrow_mut(), href.as_str()).is_err() {
            return Err(throw_invalid_url(&ctx, href.as_str()));
        }
        convert_trailing_space(&mut self.url.borrow_mut());
        Ok(href.0)
    }

    #[qjs(get)]
    pub fn origin(&self) -> String {
        quirks::origin(&self.url.borrow()).to_string()
    }

    #[qjs(get)]
    pub fn password(&self) -> String {
        quirks::password(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "password")]
    pub fn set_password(&mut self, password: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        let _ = quirks::set_password(&mut self.url.borrow_mut(), password.as_str());
        password.0
    }

    #[qjs(get)]
    pub fn pathname(&self) -> String {
        quirks::pathname(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "pathname")]
    pub fn set_pathname(&mut self, pathname: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        quirks::set_pathname(&mut self.url.borrow_mut(), pathname.as_str());
        pathname.0
    }

    #[qjs(get)]
    pub fn port(&self) -> String {
        quirks::port(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "port")]
    pub fn set_port(&mut self, port: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        if !port.as_str().starts_with('-') {
            let _ = quirks::set_port(&mut self.url.borrow_mut(), port.as_str());
        }
        port.0
    }

    #[qjs(get)]
    pub fn protocol(&self) -> String {
        quirks::protocol(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "protocol")]
    pub fn set_protocol(&mut self, protocol: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        let _ = quirks::set_protocol(&mut self.url.borrow_mut(), protocol.as_str());
        protocol.0
    }

    #[qjs(get)]
    pub fn search(&self) -> String {
        quirks::search(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "search")]
    pub fn set_search(&mut self, search: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        self.search_params.borrow().changed();
        quirks::set_search(&mut self.url.borrow_mut(), search.as_str());
        search.0
    }

    #[qjs(get)]
    pub fn search_params(&self) -> &Value<'js> {
        self.search_params.as_value()
    }

    #[qjs(get, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        stringify!(URL)
    }

    #[qjs(get)]
    pub fn username(&self) -> String {
        quirks::username(&self.url.borrow()).to_string()
    }

    #[qjs(set, rename = "username")]
    pub fn set_username(&mut self, username: UsvString) -> String {
        convert_trailing_space(&mut self.url.borrow_mut());

        let _ = quirks::set_username(&mut self.url.borrow_mut(), username.as_str());
        username.0
    }

    //
    // Static methods
    //

    #[qjs(static)]
    pub fn can_parse(ctx: Ctx<'js>, input: Opt<Value<'js>>, base: Opt<Value<'js>>) -> Result<bool> {
        Ok(Self::parse_url_parts(&ctx, input, base)?.is_ok())
    }

    #[qjs(static)]
    pub fn parse(
        ctx: Ctx<'js>,
        input: Opt<Value<'js>>,
        base: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        match Self::parse_url_parts(&ctx, input, base)? {
            Ok(url) => Self::from_url(ctx.clone(), url)?.into_js(&ctx),
            Err(_) => Null.into_js(&ctx),
        }
    }

    //
    // Instance methods
    //

    #[qjs(rename = "toString")]
    pub fn to_string_value(&self) -> String {
        self.href()
    }

    #[qjs(rename = PredefinedAtom::ToJSON)]
    pub fn to_json(&self) -> String {
        self.href()
    }
}

impl<'js> std::fmt::Display for URL<'js> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.href())
    }
}

impl<'js> URL<'js> {
    fn parse_url_parts(
        ctx: &Ctx<'js>,
        input: Opt<Value<'js>>,
        base: Opt<Value<'js>>,
    ) -> Result<std::result::Result<Url, String>> {
        let Some(input_val) = input.into_inner() else {
            return Err(throw_coded(
                ctx,
                CodedError::Type,
                "ERR_MISSING_ARGS",
                "The \"url\" argument must be specified",
            ));
        };

        let input_str = if let Some(obj) = input_val.as_object() {
            if let Some(url_inst) = Class::<URL>::from_object(obj) {
                url_inst.borrow().url.borrow().as_str().to_string()
            } else {
                UsvString::from_js(ctx, input_val)?.0
            }
        } else {
            UsvString::from_js(ctx, input_val)?.0
        };

        let base = base.into_inner().filter(|value| !value.is_undefined());
        if let Some(base) = base {
            let base_str = if base.is_null() {
                "null".to_string()
            } else if let Some(obj) = base.as_object() {
                if let Some(url_inst) = Class::<URL>::from_object(obj) {
                    url_inst.borrow().url.borrow().as_str().to_string()
                } else {
                    UsvString::from_js(ctx, base)?.0
                }
            } else {
                UsvString::from_js(ctx, base)?.0
            };

            let Ok(base_url) = base_str.parse::<Url>() else {
                return Ok(Err(input_str));
            };
            let Ok(url) = base_url.join(&input_str) else {
                return Ok(Err(input_str));
            };
            return Ok(Ok(url));
        }

        match input_str.parse::<Url>() {
            Ok(url) => Ok(Ok(url)),
            Err(_) => Ok(Err(input_str)),
        }
    }

    pub fn from_str(ctx: Ctx<'js>, input: &str) -> Result<Self> {
        let url: Url = input.parse().map_err(|_| throw_invalid_url(&ctx, input))?;
        Self::from_url(ctx, url)
    }

    pub fn from_url(ctx: Ctx<'js>, url: Url) -> Result<Self> {
        let url = Rc::new(RefCell::new(url));
        let search_params = URLSearchParams::from_url(&url);
        let search_params = Class::instance(ctx, search_params)?;

        Ok(Self { url, search_params })
    }

    /// Borrow the underlying WHATWG [`Url`].
    pub fn inner(&self) -> std::cell::Ref<'_, Url> {
        self.url.borrow()
    }
}
