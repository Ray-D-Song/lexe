// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::result::ResultExt;
use lexe_utils::{any_of::AnyOf4, bytes::ObjectBytes, object::ObjectExt};
use rquickjs::{prelude::Opt, Class, Ctx, Error, FromJs, Object, Result, Value};

use crate::HyperClient;

#[rquickjs::class]
#[derive(rquickjs::JsLifetime, rquickjs::class::Trace)]
pub struct Agent {
    #[qjs(skip_trace)]
    connector: Option<crate::RequestConnector>,
    #[qjs(skip_trace)]
    client: Option<HyperClient>,
    #[qjs(skip_trace)]
    keep_alive: bool,
    #[qjs(skip_trace)]
    keep_alive_msecs: u64,
    #[qjs(skip_trace)]
    max_sockets: f64,
    #[qjs(skip_trace)]
    max_free_sockets: usize,
    #[qjs(skip_trace)]
    max_total_sockets: f64,
}

impl Agent {
    pub(crate) fn connector(&self) -> Option<crate::RequestConnector> {
        self.connector.clone()
    }

    pub fn client(&self, ctx: &Ctx<'_>) -> Result<HyperClient> {
        match &self.client {
            Some(client) => Ok(client.clone()),
            None => crate::client_request::hyper_client(ctx),
        }
    }

    pub(crate) fn new_global<'js>(ctx: &Ctx<'js>) -> Result<Class<'js, Self>> {
        let opts = Object::new(ctx.clone())?;
        opts.set("keepAlive", true)?;
        opts.set("timeout", 5000)?;
        // Requests with globalAgent use the same lazy pool as requests
        // without an explicit agent. Importing https needs no TLS client.
        Self::create(
            ctx.clone(),
            opts,
            AgentOptions {
                keep_alive: Some(true),
                ..Default::default()
            },
            None,
        )
    }

    fn create<'js>(
        ctx: Ctx<'js>,
        raw_options: Object<'js>,
        options: AgentOptions,
        connector: Option<crate::RequestConnector>,
    ) -> Result<Class<'js, Self>> {
        let instance = Class::instance(
            ctx.clone(),
            Self {
                client: connector.clone().map(crate::client_from_connector),
                connector,
                keep_alive: options.keep_alive.unwrap_or(false),
                keep_alive_msecs: options.keep_alive_msecs.unwrap_or(1000),
                max_sockets: options.max_sockets.unwrap_or(f64::INFINITY),
                max_free_sockets: options.max_free_sockets.unwrap_or(256),
                max_total_sockets: options.max_total_sockets.unwrap_or(f64::INFINITY),
            },
        )?;
        instance.set("options", raw_options)?;
        instance.set("totalSocketCount", 0)?;
        instance.set("sockets", Object::new(ctx.clone())?)?;
        instance.set("freeSockets", Object::new(ctx.clone())?)?;
        instance.set("requests", Object::new(ctx)?)?;
        Ok(instance)
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl Agent {
    #[qjs(constructor)]
    pub fn new<'js>(ctx: Ctx<'js>, options_val: Opt<Value<'js>>) -> Result<Class<'js, Self>> {
        let (raw, mut options) = match options_val.0 {
            Some(v) if !v.is_undefined() && !v.is_null() => {
                let parsed = AgentOptions::from_js(&ctx, v.clone())?;
                (Object::from_js(&ctx, v)?, parsed)
            },
            _ => (Object::new(ctx.clone())?, AgentOptions::default()),
        };
        let config = lexe_tls::build_client_config(lexe_tls::BuildClientConfigOptions {
            reject_unauthorized: options.reject_unauthorized.unwrap_or(true),
            ca: options.ca.take(),
            allow_partial_trust_chain: options.allow_partial_trust_chain,
        })
        .or_throw_msg(&ctx, "Failed to build TLS config")?;
        let allow_h2 = matches!(crate::get_http_version(), crate::HttpVersion::Http2);
        let connector = crate::build_connector(Some(config), allow_h2)
            .or_throw_msg(&ctx, "Failed to build HTTPS connector")?;
        Self::create(ctx, raw, options, Some(connector))
    }

    #[qjs(get, enumerable)]
    fn protocol(&self) -> &'static str {
        "https:"
    }

    #[qjs(get, enumerable)]
    fn default_port(&self) -> u16 {
        443
    }

    #[qjs(get, enumerable)]
    fn keep_alive(&self) -> bool {
        self.keep_alive
    }

    #[qjs(set, rename = "keepAlive")]
    fn set_keep_alive(&mut self, value: bool) {
        self.keep_alive = value;
    }

    #[qjs(get, enumerable)]
    fn keep_alive_msecs(&self) -> u64 {
        self.keep_alive_msecs
    }

    #[qjs(get, enumerable)]
    fn max_sockets(&self) -> f64 {
        self.max_sockets
    }

    #[qjs(set, rename = "maxSockets")]
    fn set_max_sockets(&mut self, value: f64) {
        self.max_sockets = value;
    }

    #[qjs(get, enumerable)]
    fn max_free_sockets(&self) -> usize {
        self.max_free_sockets
    }

    #[qjs(set, rename = "maxFreeSockets")]
    fn set_max_free_sockets(&mut self, value: usize) {
        self.max_free_sockets = value;
    }

    #[qjs(get, enumerable)]
    fn max_total_sockets(&self) -> f64 {
        self.max_total_sockets
    }

    #[qjs(set, rename = "maxTotalSockets")]
    fn set_max_total_sockets(&mut self, value: f64) {
        self.max_total_sockets = value;
    }

    pub fn get_name(&self, options: Opt<Object<'_>>) -> Result<String> {
        let Some(opts) = options.0 else {
            return Ok("localhost:443:".to_string());
        };
        let host = opts
            .get_optional::<_, String>("host")?
            .or(opts.get_optional::<_, String>("hostname")?)
            .unwrap_or_else(|| "localhost".to_string());
        let port = if let Some(val) = opts.get_optional::<_, Value>("port")? {
            if let Some(n) = val.as_number() {
                format!("{}", n as u16)
            } else if let Some(s) = val.as_string() {
                s.to_string()?
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let local_addr = opts
            .get_optional::<_, String>("localAddress")?
            .unwrap_or_default();
        Ok(format!("{host}:{port}:{local_addr}"))
    }
}

#[derive(Default)]
pub struct AgentOptions {
    reject_unauthorized: Option<bool>,
    ca: Option<Vec<Vec<u8>>>,
    allow_partial_trust_chain: bool,
    keep_alive: Option<bool>,
    keep_alive_msecs: Option<u64>,
    max_sockets: Option<f64>,
    max_free_sockets: Option<usize>,
    max_total_sockets: Option<f64>,
}

impl<'js> FromJs<'js> for AgentOptions {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let ty_name = value.type_name();
        let obj = value
            .as_object()
            .ok_or(Error::new_from_js(ty_name, "Object"))?;

        let reject_unauthorized = obj.get_optional::<_, bool>("rejectUnauthorized")?;
        let keep_alive = obj.get_optional::<_, bool>("keepAlive")?;
        let keep_alive_msecs = obj
            .get_optional::<_, f64>("keepAliveMsecs")?
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n as u64);
        let max_sockets = obj.get_optional::<_, f64>("maxSockets")?;
        let max_free_sockets = obj
            .get_optional::<_, f64>("maxFreeSockets")?
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n as usize);
        let max_total_sockets = obj.get_optional::<_, f64>("maxTotalSockets")?;
        let ca = obj
            .get_optional::<_, AnyOf4<String, Vec<String>, ObjectBytes, Vec<ObjectBytes>>>("ca")?
            .map(|ca| {
                let ca = match ca {
                    AnyOf4::A(ca) => vec![ca.into_bytes()],
                    AnyOf4::B(ca) => ca.into_iter().map(|ca| ca.into_bytes()).collect(),
                    AnyOf4::C(ca) => vec![ca.into_bytes(ctx)?],
                    AnyOf4::D(ca) => ca
                        .into_iter()
                        .map(|ca| ca.into_bytes(ctx))
                        .collect::<Result<Vec<_>>>()?,
                };
                Ok::<_, Error>(ca)
            })
            .transpose()?;

        Ok(Self {
            reject_unauthorized,
            ca,
            allow_partial_trust_chain: obj.get_optional("allowPartialTrustChain")?.unwrap_or(false),
            keep_alive,
            keep_alive_msecs,
            max_sockets,
            max_free_sockets,
            max_total_sockets,
        })
    }
}

fn queue_key<'js>(ctx: &Ctx<'js>, tls: bool) -> Result<rquickjs::Symbol<'js>> {
    rquickjs::Symbol::new_global(
        ctx.clone(),
        if tls {
            "lexe.https.schedule"
        } else {
            "lexe.http.schedule"
        },
    )
}

pub(crate) fn install_queue<'js>(ctx: &Ctx<'js>, module: &Object<'js>, tls: bool) -> Result<()> {
    if tls {
        use lexe_events::{Emitter, EventEmitter};
        if let Some(proto) = Class::<Agent>::prototype(ctx)? {
            proto.set_prototype(Some(&EventEmitter::add_event_emitter_prototype(ctx)?))?;
        }
    }
    let factory: rquickjs::Function = ctx.eval(include_str!("agent_queue.js"))?;
    let assign = rquickjs::Function::new(
        ctx.clone(),
        crate::client_request::ClientRequest::assign_socket,
    )?;
    let reusable =
        rquickjs::Function::new(ctx.clone(), crate::client_request::connection::reusable)?;
    let schedule: rquickjs::Function = factory.call((module.clone(), assign, reusable))?;
    if let Some(proto) = Class::<crate::client_request::ClientRequest>::prototype(ctx)? {
        proto.prop(
            queue_key(ctx, tls)?,
            rquickjs::object::Property::from(schedule).configurable(),
        )?;
    }
    Ok(())
}

pub(crate) fn queue_request<'js>(
    ctx: &Ctx<'js>,
    tls: bool,
    agent: Option<Value<'js>>,
    options: Object<'js>,
    request: Object<'js>,
    signal: Option<Value<'js>>,
    allow_reuse: bool,
) -> Result<(
    Option<rquickjs::Promise<'js>>,
    Option<rquickjs::Function<'js>>,
)> {
    let schedule: rquickjs::Function = request.get(queue_key(ctx, tls)?)?;
    let slot: rquickjs::Array = schedule.call((request, agent, options, signal, allow_reuse))?;
    Ok((slot.get(0)?, slot.get(1)?))
}
