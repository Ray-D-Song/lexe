// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    collections::HashMap,
    io::{stderr, stdout, IsTerminal, Write},
    time::Instant,
};

use lexe_utils::trace_events::{self as events, json};

const TRACE_GROUP: &str = "node,node.console";

fn trace_count(label: &str, count: u64) {
    if events::enabled(TRACE_GROUP) {
        events::emit(
            TRACE_GROUP,
            &format!("count::{label}"),
            'C',
            None,
            || json!({"data":count}),
        );
    }
}

fn trace_time(label: &str, phase: char, id: Option<u64>) {
    if id.is_some() && events::enabled(TRACE_GROUP) {
        events::emit(TRACE_GROUP, &format!("time::{label}"), phase, id, || {
            json!({})
        });
    }
}

use lexe_logging::{format_inspect, format_values_with_options, FormatOptions, NEWLINE};
use lexe_utils::{
    module::ModuleInfo,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    atom::PredefinedAtom,
    class::{Trace, Tracer},
    function::{Opt, This},
    module::{Declarations, Exports, ModuleDef},
    prelude::Rest,
    qjs, Class, Coerced, Ctx, Error, Exception, Function, JsLifetime, Object, Result, Value,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    Auto,
    Always,
    Never,
}

#[rquickjs::class]
pub struct Console<'js> {
    writer: Function<'js>,
    stdout: Option<Object<'js>>,
    stderr: Option<Object<'js>>,
    inspect_options: Option<Object<'js>>,
    ignore_errors: bool,
    color_mode: ColorMode,
    group_indentation: usize,
    counts: HashMap<String, u64>,
    timers: HashMap<String, (Instant, Option<u64>)>,
    /// Nesting depth from `console.group`.
    indent: usize,
}

impl<'js> Trace<'js> for Console<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.writer.trace(tracer);
        if let Some(stdout) = &self.stdout {
            stdout.trace(tracer);
        }
        if let Some(stderr) = &self.stderr {
            stderr.trace(tracer);
        }
        if let Some(opts) = &self.inspect_options {
            opts.trace(tracer);
        }
    }
}

unsafe impl<'js> JsLifetime<'js> for Console<'js> {
    type Changed<'to> = Console<'to>;
}

impl<'js> Console<'js> {
    fn new_native(writer: Function<'js>) -> Self {
        Self {
            writer,
            stdout: None,
            stderr: None,
            inspect_options: None,
            ignore_errors: true,
            color_mode: ColorMode::Auto,
            group_indentation: 2,
            counts: HashMap::new(),
            timers: HashMap::new(),
            indent: 0,
        }
    }

    fn throw_coded(ctx: &Ctx<'js>, ctor_name: &str, code: &str, message: &str) -> Error {
        if let Ok(ctor) = ctx.globals().get::<_, Function>(ctor_name) {
            if let Ok(err) = ctor.call::<_, Object>((message,)) {
                let _ = err.set("code", code);
                return ctx.throw(err.into_value());
            }
        }
        Exception::throw_type(ctx, message)
    }

    fn is_writable_stream(val: &Value<'js>) -> bool {
        val.as_object()
            .and_then(|o| o.get::<_, Value>("write").ok())
            .is_some_and(|w| w.is_function())
    }

    fn parse_color_mode(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<ColorMode> {
        if val.is_undefined() {
            return Ok(ColorMode::Auto);
        }
        if let Some(b) = val.as_bool() {
            return Ok(if b {
                ColorMode::Always
            } else {
                ColorMode::Never
            });
        }
        if let Some(s) = val.as_string() {
            if s.to_string()? == "auto" {
                return Ok(ColorMode::Auto);
            }
        }
        let received = format_inspect(
            ctx,
            val.clone(),
            &mut FormatOptions::new(ctx, false, false)?,
        )?;
        Err(Self::throw_coded(
            ctx,
            "TypeError",
            "ERR_INVALID_ARG_VALUE",
            &format!(
                "The argument 'colorMode' must be one of: 'auto', true, false. Received {received}"
            ),
        ))
    }

    fn parse_group_indentation(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<usize> {
        if val.is_undefined() {
            return Ok(2);
        }
        let Some(num) = val.as_number() else {
            return Err(Self::throw_coded(
                ctx,
                "TypeError",
                "ERR_INVALID_ARG_TYPE",
                "The \"groupIndentation\" argument must be of type number",
            ));
        };
        if !num.is_finite() || num.fract() != 0.0 {
            return Err(Self::throw_coded(ctx,"RangeError","ERR_OUT_OF_RANGE",
                &format!("The value of \"groupIndentation\" is out of range. It must be an integer. Received {num}")));
        }
        if !(0.0..=1000.0).contains(&num) {
            return Err(Self::throw_coded(
                ctx,
                "RangeError",
                "ERR_OUT_OF_RANGE",
                &format!(
                    "The value of \"groupIndentation\" is out of range. It must be >= 0 && <= 1000. Received {num}"
                ),
            ));
        }
        Ok(num as usize)
    }

    fn label_string(_ctx: &Ctx<'_>, label: Opt<Value<'_>>) -> Result<String> {
        match label.0 {
            None => Ok("default".to_string()),
            Some(value) if value.is_undefined() => Ok("default".to_string()),
            Some(value) => Ok(value.get::<Coerced<String>>()?.0),
        }
    }

    fn emit_warning(ctx: &Ctx<'js>, message: String) -> Result<()> {
        let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.process")?;
        if let Some(proc) = ctx.globals().get::<_, Option<Object>>(key)? {
            let emit: Function = proc.get("emitWarning")?;
            emit.call::<_, ()>((This(proc), message))?;
        }
        Ok(())
    }

    fn target_stream(&self, ctx: &Ctx<'js>, use_stderr: bool) -> Option<Object<'js>> {
        let configured = if use_stderr {
            &self.stderr
        } else {
            &self.stdout
        };
        if let Some(stream) = configured {
            return Some(stream.clone());
        }
        // Global console methods must observe changes to process.std*.write.
        let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.process").ok()?;
        let proc = ctx.globals().get::<_, Object>(key).ok()?;
        proc.get(if use_stderr { "stderr" } else { "stdout" }).ok()
    }

    fn resolve_colors(&self, ctx: &Ctx<'js>, use_stderr: bool) -> bool {
        match self.color_mode {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => {
                // CI providers can advertise color support even when the
                // destination is a pipe. Only an explicit override wins there.
                if let Some(level) = lexe_utils::env_store::current_env_map(ctx)
                    .read()
                    .unwrap()
                    .get("FORCE_COLOR")
                {
                    return matches!(level.as_str(), "" | "1" | "2" | "3" | "true");
                }
                if let Some(stream) = self.target_stream(ctx, use_stderr) {
                    if !stream.get::<_, bool>("isTTY").unwrap_or(false) {
                        return false;
                    }
                    if let Ok(depth) = stream.get::<_, Function>("getColorDepth") {
                        match depth.call::<_, f64>((This(stream),)) {
                            Ok(depth) => return depth > 2.0,
                            Err(_) => {
                                let _ = ctx.catch();
                            },
                        }
                    }
                    true
                } else if use_stderr {
                    stderr().is_terminal()
                } else {
                    stdout().is_terminal()
                }
            },
        }
    }

    fn build_format_options(
        &self,
        ctx: &Ctx<'js>,
        use_stderr: bool,
        default_newline: bool,
        override_opts: Option<&Object<'js>>,
    ) -> Result<FormatOptions<'js>> {
        let default_color = self.resolve_colors(ctx, use_stderr);
        match (&self.inspect_options, override_opts) {
            (Some(base), Some(over)) => {
                let merged = Object::new(ctx.clone())?;
                for key in base.keys::<String>().flatten() {
                    if let Ok(val) = base.get::<&str, Value>(key.as_str()) {
                        merged.set(key.as_str(), val)?;
                    }
                }
                for key in over.keys::<String>().flatten() {
                    if let Ok(val) = over.get::<&str, Value>(key.as_str()) {
                        merged.set(key.as_str(), val)?;
                    }
                }
                FormatOptions::from_js_options(ctx, default_color, default_newline, Some(&merged))
            },
            (Some(base), None) => {
                FormatOptions::from_js_options(ctx, default_color, default_newline, Some(base))
            },
            (None, Some(over)) => {
                FormatOptions::from_js_options(ctx, default_color, default_newline, Some(over))
            },
            (None, None) => FormatOptions::new(ctx, default_color, default_newline),
        }
    }

    fn write_raw(&self, ctx: &Ctx<'js>, use_stderr: bool, text: &str) -> Result<()> {
        if let Some(stream) = self.target_stream(ctx, use_stderr) {
            let write_fn: Function = stream.get("write").map_err(|_| {
                Self::throw_coded(
                    ctx,
                    "TypeError",
                    "ERR_CONSOLE_WRITABLE_STREAM",
                    "Console expects a writable stream instance",
                )
            })?;
            match self
                .writer
                .call::<_, Value>((stream, write_fn, text, self.ignore_errors))
            {
                Ok(_) => Ok(()),
                Err(err) => {
                    if self.ignore_errors && err.is_exception() {
                        let cause = ctx.catch();
                        if cause.as_object().is_some_and(|o| {
                            o.get::<_, String>("name")
                                .as_deref()
                                .is_ok_and(|n| n == "RangeError")
                                && o.get::<_, String>("message")
                                    .as_deref()
                                    .is_ok_and(|m| m == "Maximum call stack size exceeded")
                        }) {
                            return Err(ctx.throw(cause));
                        }
                        Ok(())
                    } else {
                        Err(err)
                    }
                },
            }
        } else if use_stderr {
            let _ = stderr().write_all(text.as_bytes());
            Ok(())
        } else {
            let _ = stdout().write_all(text.as_bytes());
            Ok(())
        }
    }

    fn write_line(&self, ctx: &Ctx<'js>, use_stderr: bool, text: &str) -> Result<()> {
        let mut out = indent_lines(text, self.indent * self.group_indentation);
        out.push(NEWLINE);
        self.write_raw(ctx, use_stderr, &out)
    }

    fn format_args(
        &self,
        ctx: &Ctx<'js>,
        use_stderr: bool,
        args: Rest<Value<'js>>,
    ) -> Result<String> {
        let mut opts = self.build_format_options(ctx, use_stderr, false, None)?;
        format_values_with_options(ctx, args, &mut opts)
    }

    fn group_impl(&mut self, ctx: &Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        if !args.0.is_empty() {
            let line = self.format_args(ctx, false, args)?;
            self.write_line(ctx, false, &line)?;
        }
        self.indent += 1;
        Ok(())
    }

    fn render_cell(&self, ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
        if value.is_function() {
            let name: String = value.as_function().unwrap().get("name").unwrap_or_default();
            return Ok(if name.is_empty() {
                "[Function (anonymous)]".to_owned()
            } else {
                format!("[Function: {name}]")
            });
        }
        let mut opts = self.build_format_options(ctx, false, false, None)?;
        opts.color = false;
        opts.max_depth = Some(
            if !value.is_array()
                && value
                    .as_object()
                    .is_some_and(|o| o.keys::<String>().len() > 2)
            {
                -1
            } else {
                0
            },
        );
        opts.max_array_length = Some(3);
        opts.compact = Some(true);
        format_inspect(ctx, value, &mut opts)
    }

    fn build_table(
        &self,
        ctx: &Ctx<'js>,
        data: Option<Value<'js>>,
        columns: Option<Value<'js>>,
    ) -> Result<String> {
        let data = data.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        if data.is_function() {
            return self.render_cell(ctx, data);
        }
        let Some(obj) = data.as_object() else {
            return self.format_args(ctx, false, Rest(vec![data]));
        };
        let mut indices = Vec::new();
        let mut rows = Vec::new();
        let mut pairs = false;
        let preview = unsafe {
            let raw = qjs::JS_PreviewCollection(ctx.as_raw().as_ptr(), data.as_raw(), &mut pairs);
            if qjs::JS_IsException(raw) {
                return Err(Error::Exception);
            }
            Value::from_raw(ctx.clone(), raw)
        };
        if let Some(array) = preview.as_array() {
            let mut cols = vec![];
            if pairs {
                cols.push("Key".to_owned());
            }
            cols.push("Values".to_owned());
            let mut items = array.iter::<Value>();
            while let Some(value) = items.next() {
                let mut row = Vec::with_capacity(cols.len());
                let mut val = value?;
                if pairs {
                    row.push(("Key".into(), self.render_cell(ctx, val)?));
                    val = items.next().ok_or(Error::Unknown)??;
                }
                row.push(("Values".into(), self.render_cell(ctx, val)?));
                indices.push(rows.len().to_string());
                rows.push(row);
            }
            return Ok(render_table("(iteration index)", &indices, &cols, &rows));
        }
        let filter = columns.as_ref().and_then(Value::as_array);
        let mut cols = Vec::new();
        if let Some(array) = filter {
            for key in array.iter::<Coerced<String>>() {
                cols.push(key?.0);
            }
        }
        let mut primitive = false;
        for entry in obj.props::<String, Value>() {
            let (index, item) = entry?;
            indices.push(index);
            let mut row = Vec::new();
            if let Some(child) = item.as_object().filter(|_| !item.is_function()) {
                for key in child.keys::<String>() {
                    let key = key?;
                    if !cols.contains(&key) {
                        if filter.is_some() {
                            continue;
                        }
                        cols.push(key.clone());
                    }
                    let value = child.get::<_, Value>(&key)?;
                    row.push((key, self.render_cell(ctx, value)?));
                }
            } else if filter.is_none() {
                primitive = true;
                row.push(("Values".into(), self.render_cell(ctx, item)?));
            }
            rows.push(row);
        }
        if primitive {
            cols.push("Values".to_string());
        }
        Ok(render_table("(index)", &indices, &cols, &rows))
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Console<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, writer: Function<'js>, args: Rest<Value<'js>>) -> Result<Self> {
        let mut it = args.0.into_iter();
        let Some(first) = it.next() else {
            return Err(Self::throw_coded(
                &ctx,
                "TypeError",
                "ERR_CONSOLE_WRITABLE_STREAM",
                "Console expects a writable stream instance for stdout",
            ));
        };

        let (stdout_val, stderr_val, ignore_val, color_val, inspect_val, indent_val) =
            if Self::is_writable_stream(&first) {
                let stderr_arg = it
                    .next()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
                let ignore_arg = it
                    .next()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
                let undef = Value::new_undefined(ctx.clone());
                (
                    first,
                    stderr_arg,
                    ignore_arg,
                    undef.clone(),
                    undef.clone(),
                    undef,
                )
            } else if let Some(opts) = first.as_object().filter(|o| !o.is_array()) {
                let stdout_arg = opts
                    .get::<_, Value>("stdout")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                let stderr_arg = opts
                    .get::<_, Value>("stderr")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                let ignore_arg = opts
                    .get::<_, Value>("ignoreErrors")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                let color_arg = opts
                    .get::<_, Value>("colorMode")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                let inspect_arg = opts
                    .get::<_, Value>("inspectOptions")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                let indent_arg = opts
                    .get::<_, Value>("groupIndentation")
                    .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
                (
                    stdout_arg,
                    stderr_arg,
                    ignore_arg,
                    color_arg,
                    inspect_arg,
                    indent_arg,
                )
            } else {
                return Err(Self::throw_coded(
                    &ctx,
                    "TypeError",
                    "ERR_CONSOLE_WRITABLE_STREAM",
                    "Console expects a writable stream instance for stdout",
                ));
            };

        if !Self::is_writable_stream(&stdout_val) {
            return Err(Self::throw_coded(
                &ctx,
                "TypeError",
                "ERR_CONSOLE_WRITABLE_STREAM",
                "Console expects a writable stream instance for stdout",
            ));
        }
        let stdout_obj = stdout_val
            .as_object()
            .expect("validated writable stream")
            .clone();

        let stderr_obj = if stderr_val.is_undefined() {
            stdout_obj.clone()
        } else if Self::is_writable_stream(&stderr_val) {
            stderr_val
                .as_object()
                .expect("validated writable stream")
                .clone()
        } else {
            return Err(Self::throw_coded(
                &ctx,
                "TypeError",
                "ERR_CONSOLE_WRITABLE_STREAM",
                "Console expects a writable stream instance for stderr",
            ));
        };

        let ignore_errors = if ignore_val.is_undefined() {
            true
        } else if let Some(b) = ignore_val.as_bool() {
            b
        } else {
            return Err(Self::throw_coded(
                &ctx,
                "TypeError",
                "ERR_INVALID_ARG_TYPE",
                "The \"ignoreErrors\" argument must be of type boolean",
            ));
        };

        let color_mode = Self::parse_color_mode(&ctx, &color_val)?;
        let group_indentation = Self::parse_group_indentation(&ctx, &indent_val)?;

        let inspect_options = if inspect_val.is_undefined() {
            None
        } else if let Some(obj) = inspect_val.as_object().filter(|o| !o.is_array()) {
            if !color_val.is_undefined() && !obj.get::<_, Value>("colors")?.is_undefined() {
                return Err(Self::throw_coded(
                    &ctx,
                    "TypeError",
                    "ERR_INCOMPATIBLE_OPTION_PAIR",
                    r#"Option "options.inspectOptions.color" cannot be used in combination with option "colorMode""#,
                ));
            }
            Some(obj.clone())
        } else {
            return Err(lexe_utils::error::invalid_arg(
                &ctx,
                "options.inspectOptions",
                "object",
                Some(&inspect_val),
            ));
        };

        Ok(Self {
            writer,
            stdout: Some(stdout_obj),
            stderr: Some(stderr_obj),
            inspect_options,
            ignore_errors,
            color_mode,
            group_indentation,
            counts: HashMap::new(),
            timers: HashMap::new(),
            indent: 0,
        })
    }

    pub fn log(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, false, args)?;
        self.write_line(&ctx, false, &line)
    }

    pub fn clear(&self, ctx: Ctx<'js>) -> Result<()> {
        let Some(stream) = self.target_stream(&ctx, false) else {
            return Ok(());
        };
        if stream.get::<_, Value>("isTTY")?.as_bool() != Some(true) {
            return Ok(());
        }
        let dumb: bool = ctx.eval("globalThis.process?.env?.TERM === 'dumb'")?;
        if !dumb {
            self.write_raw(&ctx, false, "\x1b[1;1H\x1b[0J")?;
        }
        Ok(())
    }

    pub fn debug(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, false, args)?;
        self.write_line(&ctx, false, &line)
    }

    pub fn info(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, false, args)?;
        self.write_line(&ctx, false, &line)
    }

    pub fn dirxml(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, false, args)?;
        self.write_line(&ctx, false, &line)
    }

    pub fn trace(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let mut header = if args.0.is_empty() {
            String::from("Trace")
        } else {
            let formatted = self.format_args(&ctx, true, args)?;
            format!("Trace: {formatted}")
        };
        if let Ok(primordials) = BasePrimordials::get(&ctx) {
            if let Ok(err_obj) = primordials.constructor_error.construct::<(), Object>(()) {
                if let Ok(stack) = err_obj.get::<_, String>(PredefinedAtom::Stack) {
                    let mut frames = stack
                        .lines()
                        .map(|l| l.trim_end_matches('\r'))
                        .filter(|l| !l.trim().is_empty() && *l != "Error")
                        .peekable();
                    // Skip the internal `globalThis.console.trace` arrow wrapper frame if present.
                    if let Some(first) = frames.peek() {
                        if first.trim_start().starts_with("at trace (eval_script:") {
                            frames.next();
                        }
                    }
                    for frame in frames {
                        header.push(NEWLINE);
                        if frame.starts_with("    at ") || frame.starts_with("  at ") {
                            header.push_str(frame);
                        } else {
                            header.push_str("    ");
                            header.push_str(frame.trim_start());
                        }
                    }
                }
            }
        }
        self.write_line(&ctx, true, &header)
    }

    pub fn error(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, true, args)?;
        self.write_line(&ctx, true, &line)
    }

    pub fn warn(&self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let line = self.format_args(&ctx, true, args)?;
        self.write_line(&ctx, true, &line)
    }

    pub fn assert(
        &self,
        ctx: Ctx<'js>,
        expression: Opt<Value<'js>>,
        args: Rest<Value<'js>>,
    ) -> Result<()> {
        let truthy = match expression.0 {
            Some(val) => unsafe { qjs::JS_ToBool(ctx.as_raw().as_ptr(), val.as_raw()) > 0 },
            None => false,
        };
        if !truthy {
            let line = if args.0.is_empty() {
                String::from("Assertion failed")
            } else {
                let formatted = self.format_args(&ctx, true, args)?;
                format!("Assertion failed: {formatted}")
            };
            self.write_line(&ctx, true, &line)?;
        }
        Ok(())
    }

    pub fn count(&mut self, ctx: Ctx<'js>, label: Opt<Value<'js>>) -> Result<()> {
        let label = Self::label_string(&ctx, label)?;
        let count = *self
            .counts
            .entry(label.clone())
            .and_modify(|c| *c += 1)
            .or_insert(1);
        trace_count(&label, count);
        self.write_line(&ctx, false, &format!("{label}: {count}"))
    }

    pub fn count_reset(&mut self, ctx: Ctx<'js>, label: Opt<Value<'js>>) -> Result<()> {
        let label = Self::label_string(&ctx, label)?;
        if self.counts.remove(&label).is_none() {
            Self::emit_warning(&ctx, format!("Count for '{label}' does not exist"))?;
        } else {
            trace_count(&label, 0);
        }
        Ok(())
    }

    pub fn time(&mut self, ctx: Ctx<'js>, label: Opt<Value<'js>>) -> Result<()> {
        let label = Self::label_string(&ctx, label)?;
        if self.timers.contains_key(&label) {
            Self::emit_warning(
                &ctx,
                format!("Label '{label}' already exists for console.time()"),
            )?;
        } else {
            let id = events::enabled(TRACE_GROUP).then(events::next_id);
            trace_time(&label, 'b', id);
            self.timers.insert(label, (Instant::now(), id));
        }
        Ok(())
    }

    pub fn time_log(
        &mut self,
        ctx: Ctx<'js>,
        label: Opt<Value<'js>>,
        args: Rest<Value<'js>>,
    ) -> Result<()> {
        let label = Self::label_string(&ctx, label)?;
        if let Some((start, id)) = self.timers.get(&label) {
            trace_time(&label, 'n', *id);
            let elapsed = start.elapsed().as_millis();
            let prefix = format!("{label}: {elapsed}ms");
            if args.0.is_empty() {
                self.write_line(&ctx, false, &prefix)?;
            } else {
                let rest = self.format_args(&ctx, false, args)?;
                self.write_line(&ctx, false, &format!("{prefix} {rest}"))?;
            }
        } else {
            Self::emit_warning(
                &ctx,
                format!("No such label '{label}' for console.timeLog()"),
            )?;
        }
        Ok(())
    }

    pub fn time_end(&mut self, ctx: Ctx<'js>, label: Opt<Value<'js>>) -> Result<()> {
        let label = Self::label_string(&ctx, label)?;
        if let Some((start, id)) = self.timers.remove(&label) {
            trace_time(&label, 'e', id);
            let elapsed = start.elapsed().as_millis();
            self.write_line(&ctx, false, &format!("{label}: {elapsed}ms"))?;
        } else {
            Self::emit_warning(
                &ctx,
                format!("No such label '{label}' for console.timeEnd()"),
            )?;
        }
        Ok(())
    }

    pub fn dir(&self, ctx: Ctx<'js>, value: Value<'js>, options: Opt<Value<'js>>) -> Result<()> {
        let override_opts = options.0.as_ref().and_then(|v| v.as_object());
        let mut opts = self.build_format_options(&ctx, false, false, override_opts)?;
        // console.dir bypasses custom inspect functions by default.
        if !override_opts.is_some_and(|o| o.contains_key("customInspect").unwrap_or(false)) {
            opts.custom_inspect = false;
        }
        let line = format_inspect(&ctx, value, &mut opts)?;
        self.write_line(&ctx, false, &line)
    }

    pub fn group(&mut self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        self.group_impl(&ctx, args)
    }

    pub fn group_collapsed(&mut self, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        // Node prints the label and indents in a non-devtools sink; there is no
        // collapsible state here, so this behaves like `group`.
        self.group_impl(&ctx, args)
    }

    pub fn group_end(&mut self) {
        // `groupEnd` without a matching `group` is a no-op in Node.
        self.indent = self.indent.saturating_sub(1);
    }

    pub fn table(
        &mut self,
        ctx: Ctx<'js>,
        data: Opt<Value<'js>>,
        columns: Opt<Value<'js>>,
    ) -> Result<()> {
        if columns
            .0
            .as_ref()
            .is_some_and(|value| !value.is_undefined() && !value.is_array())
        {
            return Err(Self::throw_coded(
                &ctx,
                "TypeError",
                "ERR_INVALID_ARG_TYPE",
                "The \"properties\" argument must be an instance of Array",
            ));
        }
        let text = self.build_table(&ctx, data.0, columns.0)?;
        self.write_line(&ctx, false, &text)
    }

    #[qjs(get, enumerable, rename = "_stdout")]
    pub fn get_stdout(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(s) = &self.stdout {
            return Ok(s.clone().into_value());
        }
        if let Ok(proc_obj) = ctx.globals().get::<_, Object>("process") {
            if let Ok(val) = proc_obj.get::<_, Value>("stdout") {
                return Ok(val);
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    #[qjs(get, enumerable, rename = "_stderr")]
    pub fn get_stderr(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(s) = &self.stderr {
            return Ok(s.clone().into_value());
        }
        if let Ok(proc_obj) = ctx.globals().get::<_, Object>("process") {
            if let Ok(val) = proc_obj.get::<_, Value>("stderr") {
                return Ok(val);
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    #[qjs(get, enumerable, rename = "_ignoreErrors")]
    pub fn get_ignore_errors(&self) -> bool {
        self.ignore_errors
    }
}

pub fn log_fatal<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
    write_console_log(stderr(), &ctx, args, false)
}

pub fn log_error<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
    write_console_log(stderr(), &ctx, args, false)
}

fn write_console_log<'js, T>(
    mut output: T,
    ctx: &Ctx<'js>,
    args: Rest<Value<'js>>,
    force_colors: bool,
) -> Result<()>
where
    T: Write + IsTerminal,
{
    let is_tty = output.is_terminal();
    let mut options = FormatOptions::new(ctx, force_colors || is_tty, false)?;
    let mut result = format_values_with_options(ctx, args, &mut options)?;
    result.push(NEWLINE);
    let _ = output.write_all(result.as_bytes());
    Ok(())
}

/// Prefix each line of `text` with `spaces` spaces.
fn indent_lines(text: &str, spaces: usize) -> String {
    if spaces == 0 {
        return text.to_string();
    }
    let prefix = " ".repeat(spaces);
    let mut out = String::with_capacity(text.len() + prefix.len() * 4);
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push(NEWLINE);
        }
        out.push_str(&prefix);
        out.push_str(line);
    }
    out
}

/// Draw the box table, padding each column to its widest cell.
fn render_table(
    label: &str,
    index_cells: &[String],
    columns: &[String],
    rows: &[Vec<(String, String)>],
) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut headers: Vec<String> = vec![label.to_string()];
    headers.extend(columns.iter().cloned());

    let mut widths: Vec<usize> = headers.iter().map(|h| h.width()).collect();
    for (i, index) in index_cells.iter().enumerate() {
        widths[0] = widths[0].max(index.width());
        for (col, cell) in rows.get(i).map(|r| r.as_slice()).unwrap_or(&[]) {
            if let Some(pos) = columns.iter().position(|c| c == col) {
                widths[pos + 1] = widths[pos + 1].max(cell.width());
            }
        }
    }

    let border = |left: &str, mid: &str, right: &str| {
        let mut line = String::from(left);
        for (i, w) in widths.iter().enumerate() {
            if i > 0 {
                line.push_str(mid);
            }
            line.push_str(&"─".repeat(w + 2));
        }
        line.push_str(right);
        line
    };

    let row_line = |cells: &[String]| {
        let mut line = String::from("│");
        for (i, w) in widths.iter().enumerate() {
            let text = cells.get(i).map(|s| s.as_str()).unwrap_or("");
            line.push(' ');
            line.push_str(text);
            line.push_str(&" ".repeat(w.saturating_sub(text.width()) + 1));
            line.push('│');
        }
        line
    };

    let mut out = String::new();
    out.push_str(&border("┌", "┬", "┐"));
    out.push(NEWLINE);
    out.push_str(&row_line(&headers));
    out.push(NEWLINE);
    out.push_str(&border("├", "┼", "┤"));
    out.push(NEWLINE);
    for (i, index) in index_cells.iter().enumerate() {
        let mut cells = vec![index.clone()];
        for col in columns {
            let text = rows
                .get(i)
                .and_then(|r| r.iter().find(|(k, _)| k == col))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            cells.push(text);
        }
        out.push_str(&row_line(&cells));
        out.push(NEWLINE);
    }
    out.push_str(&border("└", "┴", "┘"));
    out
}

const CONSOLE_METHOD_NAMES: &[&str] = &[
    "assert",
    "clear",
    "count",
    "countReset",
    "debug",
    "dir",
    "dirxml",
    "error",
    "group",
    "groupCollapsed",
    "groupEnd",
    "info",
    "log",
    "table",
    "time",
    "timeEnd",
    "timeLog",
    "trace",
    "warn",
    "profile",
    "profileEnd",
    "timeStamp",
    "context",
    "createTask",
    "_stdout",
    "_stderr",
    "_ignoreErrors",
    "_times",
    "_stdoutErrorHandler",
    "_stderrErrorHandler",
];

pub struct ConsoleModule;

impl ModuleDef for ConsoleModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("Console")?;
        for name in CONSOLE_METHOD_NAMES {
            declare.declare(*name)?;
        }
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let globals = ctx.globals();
        if globals
            .get::<_, Object>("console")
            .ok()
            .and_then(|c| c.get::<_, Function>("Console").ok())
            .is_none()
        {
            init(ctx)?;
        }

        let global_console: Object = globals.get("console")?;
        let constructor: Value = global_console.get("Console")?;
        exports.export("Console", constructor)?;
        for name in CONSOLE_METHOD_NAMES {
            let fn_val: Value = global_console.get(*name)?;
            exports.export(*name, fn_val)?;
        }
        exports.export("default", global_console)?;
        Ok(())
    }
}

impl From<ConsoleModule> for ModuleInfo<ConsoleModule> {
    fn from(val: ConsoleModule) -> Self {
        ModuleInfo {
            name: "console",
            module: val,
        }
    }
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    let holder = Object::new(ctx.clone())?;
    Class::<Console>::define(&holder)?;
    let constructor: Function = holder.get("Console")?;
    // A Writable can report a failed write first via its callback, then
    // via an error event. Protect only writes made with ignoreErrors, without
    // changing how a subsequent, unrelated write is handled.
    let writer: Function = ctx.eval(r#"(() => {
      const apply = Reflect.apply;
      const noop = () => {};
      const callbacks = new WeakMap();
      return (stream, write, text, ignore) => {
        if (!ignore || typeof stream.listenerCount !== "function" ||
            typeof stream.once !== "function" || typeof stream.removeListener !== "function")
          return apply(write, stream, [text]);
        let callback = callbacks.get(stream);
        if (!callback) {
          callback = err => {
            if (err != null && !stream._writableState?.errorEmitted && !stream.listenerCount("error"))
              stream.once("error", noop);
          };
          callbacks.set(stream, callback);
        }
        const guard = !stream.listenerCount("error");
        if (guard) stream.once("error", noop);
        try {
          return apply(write, stream, [text, callback]);
        } finally {
          if (guard) stream.removeListener("error", noop);
        }
      };
    })()"#)?;
    let impl_instance = Class::instance(ctx.clone(), Console::new_native(writer.clone()))?;

    let install: Function = ctx.eval(
        r#"(function (ConsoleCtor, implObj, writer) {
  const ConsoleProto = ConsoleCtor.prototype;
  const methodNames = [
    "log",
    "info",
    "debug",
    "warn",
    "error",
    "dir",
    "time",
    "timeEnd",
    "timeLog",
    "trace",
    "assert",
    "clear",
    "count",
    "countReset",
    "group",
    "groupEnd",
    "table",
    "dirxml",
    "groupCollapsed",
  ];
  const noopNames = ["profile", "profileEnd", "timeStamp"];

  const defaultErrorHandler = () => {};
  const sharedTimes = new Map();
  Object.defineProperties(ConsoleProto, {
    _times: { value: sharedTimes, writable: true, enumerable: true, configurable: true },
    _stdoutErrorHandler: { value: defaultErrorHandler, writable: true, enumerable: true, configurable: true },
    _stderrErrorHandler: { value: defaultErrorHandler, writable: true, enumerable: true, configurable: true },
  });

  const namespaceProto = Object.create(Object.prototype);
  const globalConsole = Object.create(namespaceProto);

  Object.defineProperty(globalConsole, Symbol.toStringTag, {
    value: "console",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  const apply = Reflect.apply;
  for (const name of methodNames) {
    Object.defineProperty(ConsoleProto, name, { enumerable: true });
    Object.defineProperty(ConsoleProto[name], "name", { value: name, configurable: true });
    const channel = ["log", "info", "debug", "warn", "error"].includes(name)
      ? "console." + name : null;
    const fn = (...args) => {
      if (channel) globalThis.__diagnosticsChannelState?.publish(channel, args);
      if (name === "time" || name === "timeEnd") {
        const label = args[0] === undefined ? "default" : `${args[0]}`;
        args[0] = label;
        if (name === "timeEnd") sharedTimes.delete(label);
        else if (!sharedTimes.has(label)) sharedTimes.set(label, process.hrtime());
      }
      return apply(implObj[name], implObj, args);
    };
    Object.defineProperty(fn, "name", {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    globalConsole[name] = fn;
  }

  Object.defineProperty(globalConsole, "Console", {
    value: Console,
    writable: true,
    enumerable: true,
    configurable: true,
  });

  for (const name of noopNames) {
    const fn = () => {};
    Object.defineProperty(fn, "name", {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    globalConsole[name] = fn;
  }

  globalConsole.context = function context(options) {
    const opts = options && typeof options === "object" ? options : {};
    const stdout = opts.stdout !== undefined ? opts.stdout : globalThis.process?.stdout;
    const stderr = opts.stderr !== undefined ? opts.stderr : stdout;
    return new ConsoleCtor(writer, { ...opts, stdout, stderr });
  };

  globalConsole.createTask = function createTask(name) {
    if (typeof name !== "string") {
      const err = new TypeError('The "name" argument must be of type string. Received ' + typeof name);
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    return {
      run(fn) {
        if (typeof fn !== "function") {
          const err = new TypeError('The "fn" argument must be of type function. Received ' + typeof fn);
          err.code = "ERR_INVALID_ARG_TYPE";
          throw err;
        }
        return fn();
      },
    };
  };

  Object.defineProperties(globalConsole, {
    _stdout: {
      enumerable: false,
      configurable: true,
      get() { return implObj._stdout; },
    },
    _stderr: {
      enumerable: false,
      configurable: true,
      get() { return implObj._stderr; },
    },
    _ignoreErrors: {
      value: true,
      writable: true,
      enumerable: false,
      configurable: true,
    },
    _times: {
      value: sharedTimes,
      writable: true,
      enumerable: false,
      configurable: true,
    },
    _stdoutErrorHandler: {
      value: defaultErrorHandler,
      writable: true,
      enumerable: false,
      configurable: true,
    },
    _stderrErrorHandler: {
      value: defaultErrorHandler,
      writable: true,
      enumerable: false,
      configurable: true,
    },
  });

  // Console is callable with or without new. Bind after selecting the
  // subclass prototype so destructured methods and overrides both work.
  function Console(...args) {
    const receiver = new ConsoleCtor(writer, ...args);
    if (new.target && new.target !== Console)
      Object.setPrototypeOf(receiver, new.target.prototype);
    for (const name of methodNames) {
      const method = receiver[name];
      if (typeof method === "function") {
        const bound = method.bind(receiver);
        Object.defineProperty(bound, "name", { value: name, configurable: true });
        Object.defineProperty(receiver, name, { value: bound, enumerable: true, configurable: true, writable: true });
      }
    }
    return receiver;
  }
  Console.prototype = ConsoleProto;
  Object.defineProperty(ConsoleProto, "constructor", { value: Console, writable: true, configurable: true });
  Object.defineProperty(Console, Symbol.hasInstance, {
    value(instance) {
      return (
        (instance === globalConsole && this === Console) ||
        (typeof instance === "object" &&
          instance !== null &&
          this.prototype.isPrototypeOf(instance))
      );
    },
    writable: false,
    enumerable: false,
    configurable: false,
  });

  Object.defineProperty(globalThis, "console", {
    value: globalConsole,
    writable: true,
    enumerable: false,
    configurable: true,
  });
})"#,
    )?;
    install.call::<_, ()>((constructor, impl_instance, writer))?;
    Ok(())
}
