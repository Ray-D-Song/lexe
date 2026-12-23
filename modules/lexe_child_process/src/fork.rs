// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_utils::{env_store::snapshot_env_map, object::ObjectExt, result::ResultExt};
use rquickjs::{prelude::Rest, Class, Ctx, IntoJs, Result, Value};

use crate::{options::StdioSpec, parse_cmd_args_and_opts, spawn_with_options, ChildProcess};

pub fn fork<'js>(
    ctx: Ctx<'js>,
    module_path: String,
    args_and_opts: Rest<Value<'js>>,
) -> Result<Class<'js, ChildProcess<'js>>> {
    lexe_utils::permissions::ensure_child_process(&ctx)?;
    let options = match args_and_opts.first() {
        Some(v) if v.is_object() && !v.is_array() => v.as_object(),
        _ => args_and_opts.get(1).and_then(Value::as_object),
    };
    let mut exec_path = None;
    let mut stdio = StdioSpec::Inherit;
    if let Some(options) = options {
        exec_path = options.get_optional::<_, String>("execPath")?;
        if options.get_optional("silent")?.unwrap_or(false) {
            stdio = StdioSpec::Pipe;
        }
    }
    let exe = match exec_path {
        Some(path) => path,
        None => std::env::current_exe()
            .or_throw(&ctx)?
            .to_string_lossy()
            .into_owned(),
    };
    let (module, args, mut opts) = parse_cmd_args_and_opts(
        &ctx,
        module_path.into_js(&ctx)?,
        args_and_opts.first().cloned(),
        args_and_opts.get(1).cloned(),
        false,
        vec![stdio.clone(), stdio.clone(), stdio, StdioSpec::Ipc],
        true,
    )?;

    // The module is argv[1]. Let the child resolve it relative to its own cwd.
    // Use the same pipe, IPC and exit handling as spawn, including stdio overrides.
    let mut argv = vec![module];
    argv.extend(args.unwrap_or_default());
    opts.shell = None;
    let env = opts.env.get_or_insert_with(|| snapshot_env_map(&ctx));
    env.insert("LEXE_FORK_CHILD".into(), "1".into());
    spawn_with_options(ctx, exe, Some(argv), opts)
}
