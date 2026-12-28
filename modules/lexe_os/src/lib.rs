// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use lexe_utils::{
    module::{export_default, ModuleInfo},
    sysinfo::{ARCH, PLATFORM},
};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Ctx, Exception, Result,
};

#[cfg(feature = "system")]
use sysinfo::System;

#[cfg(unix)]
use self::unix::{
    get_priority, get_release, get_type, get_user_info, get_version, set_priority, DEV_NULL, EOL,
};
#[cfg(windows)]
use self::windows::{
    get_priority, get_release, get_type, get_user_info, get_version, set_priority, DEV_NULL, EOL,
};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(feature = "network")]
use self::network::get_network_interfaces;
#[cfg(feature = "statistics")]
use self::statistics::{get_cpus, get_free_mem, get_total_mem};

pub mod constants;
#[cfg(feature = "network")]
mod network;
#[cfg(feature = "statistics")]
mod statistics;

fn get_available_parallelism() -> usize {
    num_cpus::get()
}

fn get_endianness() -> &'static str {
    #[cfg(target_endian = "little")]
    {
        "LE"
    }
    #[cfg(target_endian = "big")]
    {
        "BE"
    }
}

fn get_home_dir(ctx: Ctx<'_>) -> Result<String> {
    home::home_dir()
        .map(|val| val.to_string_lossy().into_owned())
        .ok_or_else(|| Exception::throw_message(&ctx, "Could not determine home directory"))
}

#[cfg(feature = "system")]
fn get_host_name(ctx: Ctx<'_>) -> Result<String> {
    System::host_name().ok_or_else(|| Exception::throw_reference(&ctx, "System::host_name"))
}

#[cfg(feature = "system")]
fn get_load_avg() -> Vec<f64> {
    let load_avg = System::load_average();

    vec![load_avg.one, load_avg.five, load_avg.fifteen]
}

#[cfg(feature = "system")]
fn get_machine() -> String {
    System::cpu_arch()
}

fn integer(
    ctx: &Ctx<'_>,
    name: &str,
    value: Option<&rquickjs::Value<'_>>,
    min: i32,
    max: i32,
) -> Result<i32> {
    let n = value
        .and_then(|v| v.as_number())
        .ok_or_else(|| lexe_utils::error::invalid_arg(ctx, name, "number", value))?;
    if n.fract() != 0.0 || n < min as f64 || n > max as f64 {
        return Err(lexe_utils::error::out_of_range(ctx,
            &format!("The value of \"{name}\" is out of range. It must be an integer >= {min} and <= {max}. Received {n}")));
    }
    Ok(n as i32)
}

fn pid_arg(ctx: &Ctx<'_>, value: Option<&rquickjs::Value<'_>>) -> Result<u32> {
    if value.is_none_or(|v| v.is_undefined()) {
        return Ok(0);
    }
    Ok(integer(ctx, "pid", value, i32::MIN, i32::MAX)? as u32)
}

fn priority_args(ctx: &Ctx<'_>, args: &[rquickjs::Value<'_>]) -> Result<(u32, i32)> {
    let (pid, priority) = if args.get(1).is_none_or(|arg| arg.is_undefined()) {
        (0, args.first())
    } else {
        (
            integer(ctx, "pid", args.first(), i32::MIN, i32::MAX)? as u32,
            args.get(1),
        )
    };
    Ok((pid, integer(ctx, "priority", priority, -20, 19)?))
}

// Read this context's live environment, including a worker's private snapshot.
const INSTALL: &str = r#"(function (os, fallback) {
  const windows = os.platform() === "win32";
  const info = os.userInfo;
  os.userInfo = function userInfo(options) {
    const encoding = options?.encoding;
    const user = info();
    if (encoding === "buffer") {
      for (const field of ["username", "homedir", "shell"]) {
        if (user[field] != null) user[field] = Buffer.from(user[field]);
      }
    }
    return user;
  };
  os.tmpdir = function tmpdir() {
    const env = globalThis.process?.env;
    if (!env) return fallback();
    const path = windows
      ? env.TEMP || env.TMP || (env.SystemRoot || env.windir) + "\\temp"
      : env.TMPDIR || env.TMP || env.TEMP || "/tmp";
    return path.length > 1 && (windows ? path.endsWith("\\") && !path.endsWith(":\\") : path.endsWith("/"))
      ? path.slice(0, -1) : path;
  };
  Object.defineProperty(os, "EOL", { writable: false });
  Object.defineProperty(os, "devNull", { writable: false });
  for (const name of ["homedir", "hostname", "uptime"]) {
    const call = os[name];
    if (call) call.withoutStackTrace = function checkError() {
      try { return call(); }
      catch (error) {
        if (error instanceof Error) Error.captureStackTrace(error, checkError);
        throw error;
      }
    };
  }
  for (const name of ["arch", "availableParallelism", "endianness", "freemem", "homedir",
      "hostname", "machine", "platform", "release", "tmpdir", "totalmem", "type", "uptime", "version"]) {
    if (typeof os[name] === "function") {
      const method = os[name];
      method[Symbol.toPrimitive] = () => method();
    }
  }
})"#;

#[cfg(feature = "system")]
fn get_uptime() -> u64 {
    System::uptime()
}

pub struct OsModule;

impl ModuleDef for OsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("arch")?;
        declare.declare("availableParallelism")?;
        declare.declare("constants")?;
        declare.declare("devNull")?;
        declare.declare("endianness")?;
        declare.declare("EOL")?;
        declare.declare("getPriority")?;
        declare.declare("homedir")?;
        declare.declare("platform")?;
        declare.declare("release")?;
        declare.declare("setPriority")?;
        declare.declare("tmpdir")?;
        declare.declare("type")?;
        declare.declare("userInfo")?;
        declare.declare("version")?;

        #[cfg(feature = "network")]
        {
            declare.declare("networkInterfaces")?;
        }

        #[cfg(feature = "statistics")]
        {
            declare.declare("cpus")?;
            declare.declare("freemem")?;
            declare.declare("totalmem")?;
        }
        #[cfg(feature = "system")]
        {
            declare.declare("hostname")?;
            declare.declare("loadavg")?;
            declare.declare("machine")?;
            declare.declare("uptime")?;
        }
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            default.set("arch", Func::from(|| ARCH))?;
            default.set(
                "availableParallelism",
                Func::from(get_available_parallelism),
            )?;
            default.prop(
                "constants",
                rquickjs::object::Property::from(constants::create_os_constants(ctx)?).enumerable(),
            )?;
            default.set("devNull", DEV_NULL)?;
            default.set("endianness", Func::from(get_endianness))?;
            default.set("EOL", EOL)?;
            default.set("getPriority", Func::from(get_priority))?;
            default.set("homedir", Func::from(get_home_dir))?;
            default.set("platform", Func::from(|| PLATFORM))?;
            default.set("release", Func::from(get_release))?;
            default.set("setPriority", Func::from(set_priority))?;
            default.set("type", Func::from(get_type))?;
            default.set("userInfo", Func::from(get_user_info))?;
            default.set("version", Func::from(get_version))?;
            #[cfg(feature = "network")]
            {
                default.set("networkInterfaces", Func::from(get_network_interfaces))?;
            }

            #[cfg(feature = "statistics")]
            {
                default.set("cpus", Func::from(get_cpus))?;
                default.set("freemem", Func::from(get_free_mem))?;
                default.set("totalmem", Func::from(get_total_mem))?;
            }
            #[cfg(feature = "system")]
            {
                default.set("hostname", Func::from(get_host_name))?;
                default.set("loadavg", Func::from(get_load_avg))?;
                default.set("machine", Func::from(get_machine))?;
                default.set("uptime", Func::from(get_uptime))?;
            }
            let install: rquickjs::Function = ctx.eval(INSTALL)?;
            install.call((
                default.clone(),
                Func::from(|| std::env::temp_dir().to_string_lossy().into_owned()),
            ))
        })
    }
}

impl From<OsModule> for ModuleInfo<OsModule> {
    fn from(val: OsModule) -> Self {
        ModuleInfo {
            name: "os",
            module: val,
        }
    }
}

#[cfg(test)]
mod tests {
    use lexe_test::{call_test, test_async_with, ModuleEvaluator};
    use rquickjs::{Ctx, Value};

    use super::*;

    async fn run_test_return_string(
        ctx: &Ctx<'_>,
        name: &str,
        is_function: bool,
        expected_assertion: impl Fn(String),
    ) {
        ModuleEvaluator::eval_rust::<OsModule>(ctx.clone(), "os")
            .await
            .unwrap();

        let brackets = if is_function { "()" } else { "" };
        let module = ModuleEvaluator::eval_js(
            ctx.clone(),
            "test",
            &format!(
                r#"
                    import {{ {} }} from 'os';

                    export async function test() {{
                        return {}{}
                    }}
                "#,
                name, name, brackets
            ),
        )
        .await
        .unwrap();

        let result = call_test::<String, _>(ctx, &module, ()).await;
        expected_assertion(result);
    }

    async fn run_test_return_number(ctx: &Ctx<'_>, name: &str, expected_assertion: impl Fn(Value)) {
        ModuleEvaluator::eval_rust::<OsModule>(ctx.clone(), "os")
            .await
            .unwrap();

        let module = ModuleEvaluator::eval_js(
            ctx.clone(),
            "test",
            &format!(
                r#"
                    import {{ {} }} from 'os';

                    export async function test() {{
                        return {}()
                    }}
                "#,
                name, name
            ),
        )
        .await
        .unwrap();

        let result = call_test::<Value, _>(ctx, &module, ()).await;
        expected_assertion(result);
    }

    #[tokio::test]
    async fn test_available_parallelism() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_number(&ctx, "availableParallelism", |result| {
                    assert!(result.is_number()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_arch() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "type", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_devnull() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "devNull", false, |result| {
                    assert_eq!(result, DEV_NULL);
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_endianness() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "endianness", true, |result| {
                    let endianness = if cfg!(target_endian = "little") {
                        "LE".to_string()
                    } else {
                        "BE".to_string()
                    };
                    assert_eq!(result, endianness);
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_eol() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "EOL", false, |result| {
                    assert_eq!(result, EOL);
                })
                .await;
            })
        })
        .await;
    }

    #[cfg(feature = "statistics")]
    #[tokio::test]
    async fn test_freemem() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_number(&ctx, "freemem", |result| {
                    assert!(result.is_number()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_homedir() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "homedir", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[cfg(feature = "system")]
    #[tokio::test]
    async fn test_hostname() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "hostname", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[cfg(feature = "system")]
    #[tokio::test]
    async fn test_machine() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "machine", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_platform() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "platform", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_release() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "release", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_tmpdir() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "tmpdir", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[cfg(feature = "statistics")]
    #[tokio::test]
    async fn test_totalmem() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_number(&ctx, "totalmem", |result| {
                    assert!(result.is_number()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_type() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "type", true, |result| {
                    assert!(result == "Linux" || result == "Windows_NT" || result == "Darwin");
                })
                .await;
            })
        })
        .await;
    }

    #[cfg(feature = "system")]
    #[tokio::test]
    async fn test_uptime() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_number(&ctx, "uptime", |result| {
                    assert!(result.is_number()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_version() {
        test_async_with(|ctx| {
            Box::pin(async move {
                run_test_return_string(&ctx, "version", true, |result| {
                    assert!(!result.is_empty()); // platform dependant
                })
                .await;
            })
        })
        .await;
    }
}
