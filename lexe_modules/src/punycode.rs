//! Keep Node's MIT-licensed Punycode.js unbundled. Its source lines
//! identify errors in both development and minified builds.
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    Ctx, Function, Result, Value,
};

pub(crate) struct Punycode;

impl ModuleDef for Punycode {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "version",
            "ucs2",
            "decode",
            "encode",
            "toASCII",
            "toUnicode",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        const SOURCE: &str = include_str!("punycode.js");
        let mut options = rquickjs::context::EvalOptions::default();
        options.filename = Some("node:punycode".into());
        lexe_utils::ctx::register_builtin_source(ctx, "node:punycode", SOURCE)?;
        let factory: Function = ctx.eval_with_options(SOURCE, options)?;
        let process = ctx.globals().get::<_, Value>("process")?;
        lexe_utils::module::export_object(exports, factory.call((process,))?)
    }
}
