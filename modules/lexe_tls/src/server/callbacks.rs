// SPDX-License-Identifier: Apache-2.0
//! Async application callbacks around the synchronous TLS session store.
use std::sync::{Arc, Mutex};

use lexe_buffer::Buffer;
use rquickjs::{
    prelude::{Opt, This},
    Exception, Function, IntoJs, Object, Result, Value,
};
use rustls::server::StoresServerSessions;
use tokio::sync::oneshot;

use crate::backend::{random_session_handle, ServerSharedState};

type IssuedSession = Arc<Mutex<Option<(Vec<u8>, Vec<u8>)>>>;

pub(super) struct Callbacks<'js> {
    server: Object<'js>,
    resume: bool,
    issue: bool,
    pub ocsp: bool,
    issued: IssuedSession,
}

impl<'js> Callbacks<'js> {
    pub fn from_owner(owner: &Object<'js>) -> Result<Option<Self>> {
        let Some(server) = owner.get::<_, Option<Object>>("server")? else {
            return Ok(None);
        };
        let Some(count) = server.get::<_, Option<Function>>("listenerCount")? else {
            return Ok(None);
        };
        let listens = |event: &str| {
            count
                .call::<_, usize>((This(server.clone()), event))
                .map(|n| n > 0)
        };
        let resume = listens("resumeSession")?;
        let issue = listens("newSession")?;
        let ocsp = listens("OCSPRequest")?;
        Ok((resume || issue || ocsp).then(|| Self {
            server,
            resume,
            issue,
            ocsp,
            issued: Default::default(),
        }))
    }

    async fn call(
        &self,
        name: &str,
        first: Vec<u8>,
        second: Option<Value<'js>>,
    ) -> Result<Option<Vec<u8>>> {
        let ctx = self.server.ctx();
        let emit: Function = self.server.get("emit")?;
        let (tx, rx) = oneshot::channel();
        let sender = std::cell::RefCell::new(Some(tx));
        let cb = Function::new(
            ctx.clone(),
            move |err: Opt<Value<'js>>, data: Opt<Value<'js>>| {
                if let Some(tx) = sender.borrow_mut().take() {
                    let _ = tx.send((err.0, data.0));
                }
            },
        )?;
        let target = This(self.server.clone());
        let handled: bool = match second {
            Some(arg) => emit.call((target, name, Buffer(first), arg, cb))?,
            None => emit.call((target, name, Buffer(first), cb))?,
        };
        if !handled {
            return Ok(None);
        }
        let (error, data) = rx
            .await
            .map_err(|_| Exception::throw_message(ctx, "TLS callback dropped"))?;
        if let Some(err) = error.filter(|v| !v.is_undefined() && !v.is_null()) {
            return Err(ctx.throw(err));
        }
        let Some(bytes) = data.filter(|v| !v.is_undefined() && !v.is_null()) else {
            return Ok(None);
        };
        let bytes = lexe_utils::bytes::ObjectBytes::from(ctx, &bytes)?;
        Ok(Some(bytes.as_bytes(ctx)?.to_vec()))
    }

    pub async fn sessions(
        &self,
        state: Arc<ServerSharedState>,
        id: &[u8],
    ) -> Result<Arc<ServerSharedState>> {
        if !(self.resume || self.issue) {
            return Ok(state);
        }
        let lookup = if self.resume && !id.is_empty() {
            let handle = self.call("resumeSession", id.to_vec(), None).await?;
            handle.filter(|v| v.len() == 32).map(|v| (id.to_vec(), v))
        } else {
            None
        };
        Ok(Arc::new(ServerSharedState {
            session_storage: Arc::new(SessionCallbacks {
                cache: state.session_storage.clone(),
                external: self.resume,
                lookup,
                issued: self.issue.then(|| self.issued.clone()),
            }),
            ticketer: state.ticketer.clone(),
        }))
    }

    pub async fn status(&self, identity: &rustls::sign::CertifiedKey) -> Result<Option<Vec<u8>>> {
        let Some((cert, rest)) = identity.cert.split_first() else {
            return Ok(None);
        };
        let ctx = self.server.ctx();
        let issuer = if let Some(issuer) = rest.first() {
            Buffer(issuer.to_vec()).into_js(ctx)?
        } else {
            Value::new_null(ctx.clone())
        };
        let status = self
            .call("OCSPRequest", cert.to_vec(), Some(issuer))
            .await?;
        if status.as_ref().is_some_and(|v| v.len() > 0xff00) {
            return Err(Exception::throw_range(ctx, "OCSP response too large"));
        }
        Ok(status.filter(|bytes| !bytes.is_empty()))
    }

    pub async fn notify(&self) -> Result<()> {
        let issued = self.issued.lock().unwrap().take();
        if let Some((id, token)) = issued {
            self.call(
                "newSession",
                id,
                Some(Buffer(token).into_js(self.server.ctx())?),
            )
            .await?;
        }
        Ok(())
    }
}

// The session object passed to JS is an opaque, random reference into
// the bounded, policy-scoped server cache. Never deserialize data supplied
// by a listener as authenticated TLS state. Prefix keys to keep them
// disjoint from ordinary on-wire TLS 1.2 IDs (at most 32 bytes).
#[derive(Debug)]
struct SessionCallbacks {
    cache: Arc<dyn StoresServerSessions>,
    external: bool,
    lookup: Option<(Vec<u8>, Vec<u8>)>,
    issued: Option<IssuedSession>,
}

impl StoresServerSessions for SessionCallbacks {
    fn put(&self, id: Vec<u8>, value: Vec<u8>) -> bool {
        let Some(issued) = &self.issued else {
            return self.cache.put(id, value);
        };
        let Ok(token) = random_session_handle() else {
            return false;
        };
        if !self.cache.put([&token[..], &id].concat(), value) {
            return false;
        }
        *issued.lock().unwrap() = Some((id, token));
        true
    }
    fn get(&self, id: &[u8]) -> Option<Vec<u8>> {
        if !self.external {
            return self.cache.get(id);
        }
        let (key, token) = self.lookup.as_ref()?;
        if id != key.as_slice() {
            return None;
        }
        self.cache.get(&[token.as_slice(), id].concat())
    }
    fn take(&self, id: &[u8]) -> Option<Vec<u8>> {
        self.cache.take(id)
    }
    fn can_cache(&self) -> bool {
        self.cache.can_cache()
    }
}
