// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::result::ResultExt;
use lexe_utils::{any_of::AnyOf4, bytes::ObjectBytes, object::ObjectExt};
use rquickjs::{prelude::Opt, Class, Ctx, Error, Object, Result};

use crate::HyperClient;

// The public HTTP/1 pool runs on net.Socket. Keep the native connector
// associated with an HTTPS Agent for fetch() and its negotiated HTTP/2 pool.
#[rquickjs::class]
#[derive(rquickjs::JsLifetime, rquickjs::class::Trace)]
pub struct Agent {
    #[qjs(skip_trace)]
    client: Option<HyperClient>,
}

impl Agent {
    pub fn client(&self, ctx: &Ctx<'_>) -> Result<HyperClient> {
        match &self.client {
            Some(client) => Ok(client.clone()),
            None => crate::HTTP_CLIENT
                .as_ref()
                .cloned()
                .map_err(|e| rquickjs::Exception::throw_message(ctx, &e.to_string())),
        }
    }

    pub(crate) fn new_global<'js>(ctx: &Ctx<'js>) -> Result<Class<'js, Self>> {
        Class::instance(ctx.clone(), Self { client: None })
    }
}

#[rquickjs::methods]
impl Agent {
    #[qjs(constructor)]
    pub fn new<'js>(ctx: Ctx<'js>, options: Opt<Option<Object<'js>>>) -> Result<Self> {
        let Some(obj) = options.0.flatten() else {
            return Ok(Self { client: None });
        };
        let reject_unauthorized = obj.get_optional::<_, bool>("rejectUnauthorized")?;
        let ca = obj
            .get_optional::<_, AnyOf4<String, Vec<String>, ObjectBytes, Vec<ObjectBytes>>>("ca")?
            .map(|ca| {
                let ca = match ca {
                    AnyOf4::A(ca) => vec![ca.into_bytes()],
                    AnyOf4::B(ca) => ca.into_iter().map(|ca| ca.into_bytes()).collect(),
                    AnyOf4::C(ca) => vec![ca.into_bytes(&ctx)?],
                    AnyOf4::D(ca) => ca
                        .into_iter()
                        .map(|ca| ca.into_bytes(&ctx))
                        .collect::<Result<Vec<_>>>()?,
                };
                Ok::<_, Error>(ca)
            })
            .transpose()?;

        let config = lexe_tls::build_client_config(lexe_tls::BuildClientConfigOptions {
            reject_unauthorized: reject_unauthorized.unwrap_or(true),
            ca,
            allow_partial_trust_chain: obj.get_optional("allowPartialTrustChain")?.unwrap_or(false),
        })
        .or_throw_msg(&ctx, "Failed to build TLS config")?;
        let allow_h2 = matches!(crate::get_http_version(), crate::HttpVersion::Http2);
        let connector = crate::build_connector(Some(config), allow_h2)
            .or_throw_msg(&ctx, "Failed to build HTTPS connector")?;
        Ok(Self {
            client: Some(crate::client_from_connector(connector)),
        })
    }
}
