// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::env;
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixStream as StdUnixStream;

use lexe_child_process::{install_child_process_ipc, ChildIpc};
use lexe_core::vm::Vm;
use tokio::net::UnixStream;

/// Fork and spawn-with-ipc use the normal CLI parser, loaders and drain
/// loop. Only the inherited channel must be installed before user code.
pub async fn install(vm: &Vm) -> Result<ChildIpc, Box<dyn std::error::Error + Send + Sync>> {
    let fd: i32 = env::var("NODE_CHANNEL_FD")
        .map_err(|_| "missing NODE_CHANNEL_FD")?
        .parse()
        .map_err(|_| "invalid NODE_CHANNEL_FD")?;

    // Only claim a connected Unix-domain stream. The inherited socket is
    // passed by pre_exec and no other owner has been constructed for it.
    if fd < 0 {
        return Err("invalid NODE_CHANNEL_FD".into());
    }
    let std_stream = unsafe { StdUnixStream::from_raw_fd(fd) };
    std_stream.set_nonblocking(true)?;
    let stream = UnixStream::from_std(std_stream)?;

    // Install the IPC channel first: the script may use `process.send` and
    // `process.on("message")` during evaluation.
    let ipc = vm
        .ctx
        .with(|ctx| {
            let map = lexe_utils::env_store::current_env_map(&ctx);
            let mut env = map.write().unwrap();
            for key in [
                "LEXE_FORK_CHILD",
                "LEXE_FORK_SERIALIZATION",
                "NODE_CHANNEL_FD",
            ] {
                env.remove(key);
            }
            drop(env);
            let ipc = install_child_process_ipc(&ctx, stream)?;
            // Bootstrap the worker before the entry point can inspect its
            // environment, attach listeners, or create a listening socket.
            if env::var_os("NODE_UNIQUE_ID").is_some_and(|id| !id.is_empty()) {
                ctx.store_userdata(lexe_core::modules::embedded::resolver::ClusterWorker)
                    .map_err(|_| rquickjs::Error::Unknown)?;
                ctx.eval::<(), _>("require('node:cluster')")?;
            }
            Ok::<_, rquickjs::Error>(ipc)
        })
        .await
        .map_err(|e| e.to_string())?;

    Ok(ipc)
}
