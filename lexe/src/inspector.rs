//! A loopback-only CDP endpoint for runtime metadata and memory statistics.
//! Only explicit --inspect launches bind a socket. No evaluation, object
//! access or execution-control methods are exposed to network clients.
use fastwebsockets::{upgrade, Frame, OpCode, Payload};
use http_body_util::Full;
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
    Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use lexe_core::vm::Vm;
use rquickjs::runtime::AsyncWeakRuntime;
use simd_json::prelude::*;
use std::{net::Ipv4Addr, sync::Arc};
use tokio::net::TcpListener;

struct Target {
    runtime: AsyncWeakRuntime,
    id: String,
    address: String,
    url: String,
}

type Error = Box<dyn std::error::Error + Send + Sync>;

pub async fn start(vm: &Vm, port: u16) -> Result<(), Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let address = listener.local_addr()?.to_string();
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let id = format!("{:032x}", u128::from_le_bytes(random));
    let url = format!("ws://{address}/{id}");
    let target = Arc::new(Target {
        runtime: vm.runtime.weak(),
        id,
        address,
        url: url.clone(),
    });
    vm.ctx
        .with(|ctx| {
            lexe_core::modules::inspector::set_url(&ctx, url.clone());
            let process: rquickjs::Object = ctx.globals().get("process")?;
            process
                .get::<_, rquickjs::Object>("features")?
                .set("inspector", true)
        })
        .await?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let target = target.clone();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |request| http(request, target.clone())),
                    )
                    .with_upgrades()
                    .await;
            });
        }
    });
    eprintln!("Debugger listening on {url}");
    Ok(())
}

async fn http(
    mut request: Request<Incoming>,
    target: Arc<Target>,
) -> Result<Response<Full<Bytes>>, Error> {
    let headers = request.headers();
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let origin = headers.get("origin").map(|v| v.as_bytes());
    if request.method() != hyper::Method::GET
        || (host != target.address && host != target.address.replace("127.0.0.1", "localhost"))
        || !matches!(origin, None | Some(b"devtools://devtools"))
    {
        return Ok(Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Full::default())?);
    }
    let path = request.uri().path();
    if path.strip_prefix('/') == Some(target.id.as_str()) && upgrade::is_upgrade_request(&request) {
        let (reply, socket) = upgrade::upgrade(&mut request)?;
        tokio::spawn(async move {
            let _ = session(socket, target).await;
        });
        return Ok(reply.map(|_| Full::default()));
    }
    let body = match path {
        "/json" | "/json/list" => format!(
            r#"[{{"id":"{}","title":"Lexe","type":"node","webSocketDebuggerUrl":"{}"}}]"#,
            target.id, target.url
        ),
        "/json/version" => format!(
            r#"{{"Browser":"Lexe/{}","Protocol-Version":"1.3"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
        _ => {
            return Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::default())?)
        },
    };
    Ok(Response::builder()
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(body)))?)
}

async fn session(socket: upgrade::UpgradeFut, target: Arc<Target>) -> Result<(), Error> {
    let mut ws = socket.await?;
    ws.set_max_message_size(64 * 1024);
    loop {
        let frame = ws.read_frame().await?;
        if frame.opcode == OpCode::Close {
            return Ok(());
        }
        if frame.opcode != OpCode::Text || !frame.fin {
            continue;
        }
        let mut payload = frame.payload.to_vec();
        let Ok(request) = simd_json::to_borrowed_value(&mut payload) else {
            continue;
        };
        let Some(id) = request.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let method = request
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let result=match method {
            "Runtime.enable"=>{
                let event=r#"{"method":"Runtime.executionContextCreated","params":{"context":{"id":1,"name":"Lexe","origin":""}}}"#;
                ws.write_frame(Frame::text(Payload::Borrowed(event.as_bytes()))).await?;
                Some("{}".into())
            }
            "Runtime.getIsolateId"=>Some(format!(r#"{{"id":"{}"}}"#,target.id)),
            "Runtime.getHeapUsage"=>{
                let Some(runtime)=target.runtime.try_ref() else{return Ok(())};
                let usage=runtime.memory_usage().await;
                Some(format!(r#"{{"usedSize":{},"totalSize":{},"embedderHeapUsedSize":0,"backingStorageSize":{}}}"#,
                    usage.memory_used_size,usage.malloc_size,usage.binary_object_size))
            }
            "HeapProfiler.collectGarbage"=>{
                let Some(runtime)=target.runtime.try_ref() else{return Ok(())};
                runtime.run_gc().await;
                Some("{}".into())
            }
            "Runtime.disable"|"HeapProfiler.enable"|"HeapProfiler.disable"=>Some("{}".into()),
            "Schema.getDomains"=>Some(r#"{"domains":[{"name":"Runtime","version":"1.3"},{"name":"HeapProfiler","version":"1.3"}]}"#.into()),
            _=>None
        };
        let reply = match result {
            Some(body) => format!(r#"{{"id":{id},"result":{body}}}"#),
            None => {
                format!(r#"{{"id":{id},"error":{{"code":-32601,"message":"Unsupported method"}}}}"#)
            },
        };
        ws.write_frame(Frame::text(Payload::Owned(reply.into_bytes())))
            .await?;
    }
}
