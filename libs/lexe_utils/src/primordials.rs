use std::any::type_name;

use rquickjs::{
    atom::PredefinedAtom, function::Constructor, runtime::UserDataGuard, Ctx, Function, JsLifetime,
    Object, Result,
};

use crate::result::ResultExt;

#[derive(JsLifetime)]
pub struct BasePrimordials<'js> {
    // Constructors
    pub constructor_map: Constructor<'js>,
    pub constructor_set: Constructor<'js>,
    pub constructor_date: Constructor<'js>,
    pub constructor_error: Constructor<'js>,
    pub constructor_type_error: Constructor<'js>,
    pub constructor_range_error: Constructor<'js>,
    pub constructor_eval_error: Constructor<'js>,
    pub constructor_reference_error: Constructor<'js>,
    pub constructor_syntax_error: Constructor<'js>,
    pub constructor_uri_error: Constructor<'js>,
    pub constructor_regexp: Constructor<'js>,
    pub constructor_uint8array: Constructor<'js>,
    pub constructor_array_buffer: Constructor<'js>,
    pub constructor_data_view: Constructor<'js>,
    pub constructor_proxy: Constructor<'js>,
    pub constructor_object: Constructor<'js>,
    pub constructor_bool: Constructor<'js>,
    pub constructor_number: Constructor<'js>,
    pub constructor_string: Constructor<'js>,

    // Prototypes
    pub prototype_object: Object<'js>,
    pub prototype_date: Object<'js>,
    pub prototype_regexp: Object<'js>,
    pub prototype_set: Object<'js>,
    pub prototype_map: Object<'js>,
    pub prototype_error: Object<'js>,
    pub prototype_data_view: Object<'js>,

    // Functions
    pub function_date_get_time: Function<'js>,
    pub function_array_from: Function<'js>,
    pub function_to_string: Function<'js>,
    pub function_bigint: Function<'js>,
    pub function_map_entries: Function<'js>,
    pub function_map_set: Function<'js>,
    pub function_set_values: Function<'js>,
    pub function_set_add: Function<'js>,
    pub function_regexp_parts: Function<'js>,
    pub function_own_keys: Function<'js>,
    pub custom_promisify_args: rquickjs::Symbol<'js>,
    pub function_format_primitive: Function<'js>,
    pub function_array_buffer_is_view: Function<'js>,
    pub function_array_buffer_transfer: Function<'js>,
    pub function_get_own_property_descriptor: Function<'js>,
    pub function_parse_int: Function<'js>,
    pub function_parse_float: Function<'js>,

    /// Native DataView.prototype getters captured at init (immune to own-property shadowing).
    pub data_view_get_buffer: Function<'js>,
    pub data_view_get_byte_offset: Function<'js>,
    pub data_view_get_byte_length: Function<'js>,

    /// Native TypedArray.prototype getters (shared by all typed arrays, including clamped).
    pub typed_array_get_buffer: Function<'js>,
    pub typed_array_get_byte_offset: Function<'js>,
    pub typed_array_get_byte_length: Function<'js>,
    pub typed_array_get_tag: Function<'js>,
    pub typed_array_get_length: Function<'js>,
}

pub trait Primordial<'js>
where
    Self: Sized + JsLifetime<'js>,
{
    fn get<'a>(ctx: &'a Ctx<'js>) -> Result<UserDataGuard<'a, Self>> {
        let userdata = ctx.userdata::<Self>().or_throw_msg(
            ctx,
            &[
                "Userdata of ",
                type_name::<Self>(),
                " not initialized. Call init(&ctx) on this type.",
            ]
            .concat(),
        )?;

        Ok(userdata)
    }

    fn init<'a>(ctx: &'a Ctx<'js>) -> Result<()> {
        if ctx.userdata::<Self>().is_none() {
            let primoridals = Self::new(ctx)?;
            let _ = ctx.store_userdata(primoridals);
        }

        Ok(())
    }
    fn new(ctx: &Ctx<'js>) -> Result<Self>;
}

impl<'js> Primordial<'js> for BasePrimordials<'js> {
    fn new(ctx: &Ctx<'js>) -> Result<Self> {
        let globals = ctx.globals();

        let constructor_object: Constructor = globals.get(PredefinedAtom::Object)?;
        let prototype_object: Object = constructor_object.get(PredefinedAtom::Prototype)?;

        let constructor_proxy: Constructor = globals.get(PredefinedAtom::Proxy)?;

        let function_get_own_property_descriptor: Function =
            constructor_object.get(PredefinedAtom::GetOwnPropertyDescriptor)?;

        let constructor_date: Constructor = globals.get(PredefinedAtom::Date)?;
        let prototype_date: Object = constructor_date.get(PredefinedAtom::Prototype)?;
        let function_date_get_time = prototype_date.get("getTime")?;

        let constructor_map: Constructor = globals.get(PredefinedAtom::Map)?;
        let prototype_map: Object = constructor_map.get(PredefinedAtom::Prototype)?;

        let constructor_set: Constructor = globals.get(PredefinedAtom::Set)?;
        let prototype_set: Object = constructor_set.get(PredefinedAtom::Prototype)?;

        let constructor_regexp: Constructor = globals.get(PredefinedAtom::RegExp)?;
        let prototype_regexp: Object = constructor_regexp.get(PredefinedAtom::Prototype)?;
        // RegExp.prototype.flags reads ordinary properties from its receiver.
        // Structured clone must read the original flags even if a subclass
        // shadows source, flags, or individual getters.
        let function_regexp_parts = ctx.eval(
            r#"(() => {
            const getter = name => Object.getOwnPropertyDescriptor(RegExp.prototype, name)?.get;
            const source = getter("source"), apply = Reflect.apply;
            const flags = ["hasIndices", "global", "ignoreCase", "multiline", "dotAll",
                "unicode", "unicodeSets", "sticky"].map(getter);
            return re => {
                let s = "";
                for (let i = 0; i < flags.length; i++)
                    if (flags[i] && apply(flags[i], re, [])) s += "dgimsuvy"[i];
                return [apply(source, re, []), s];
            };
        })()"#,
        )?;
        let function_to_string = globals
            .get::<_, Object>("Function")?
            .get::<_, Object>(PredefinedAtom::Prototype)?
            .get("toString")?;
        let function_bigint = globals.get("BigInt")?;
        let function_map_entries = prototype_map.get("entries")?;
        let function_map_set = prototype_map.get("set")?;
        let function_set_values = prototype_set.get("values")?;
        let function_set_add = prototype_set.get("add")?;

        let constructor_uint8array: Constructor = globals.get(PredefinedAtom::Uint8Array)?;
        let constructor_arraybuffer: Constructor = globals.get(PredefinedAtom::ArrayBuffer)?;

        let constructor_error: Constructor = globals.get(PredefinedAtom::Error)?;
        let constructor_type_error: Constructor = ctx.globals().get(PredefinedAtom::TypeError)?;
        let constructor_range_error: Constructor = ctx.globals().get(PredefinedAtom::RangeError)?;
        let constructor_eval_error: Constructor = globals.get("EvalError")?;
        let constructor_reference_error: Constructor = globals.get("ReferenceError")?;
        let constructor_syntax_error: Constructor = globals.get("SyntaxError")?;
        let constructor_uri_error: Constructor = globals.get("URIError")?;
        let prototype_error: Object = constructor_error.get(PredefinedAtom::Prototype)?;

        let constructor_array: Object = globals.get(PredefinedAtom::Array)?;
        // %s uses a custom string conversion when the user supplied one.
        // Built-in conversion (for example Array#toString) would lose shape.
        let function_format_primitive = ctx.eval(
            r#"(() => {
          const source = Function.prototype.call.bind(Function.prototype.toString);
          const primitive = Symbol.toPrimitive;
          const stringify = String;
          const custom = fn => typeof fn === "function" && !source(fn).includes("[native code]");
          return (value, target) => {
            if (typeof target === "function" || custom(target[primitive]) || custom(target.toString))
              return stringify(value);
          };
        })()"#,
        )?;
        let function_own_keys = globals.get::<_, Object>("Reflect")?.get("ownKeys")?;
        let function_array_from: Function = constructor_array.get(PredefinedAtom::From)?;

        let constructor_array_buffer: Object = globals.get(PredefinedAtom::ArrayBuffer)?;
        let function_array_buffer_is_view: Function = constructor_array_buffer.get("isView")?;
        let prototype_array_buffer: Object =
            constructor_array_buffer.get(PredefinedAtom::Prototype)?;
        let function_array_buffer_transfer: Function = prototype_array_buffer.get("transfer")?;

        let constructor_data_view: Constructor = globals.get(PredefinedAtom::DataView)?;
        let prototype_data_view: Object = constructor_data_view.get(PredefinedAtom::Prototype)?;

        // Capture native DataView.prototype accessors before any user code can replace them.
        let data_view_get_buffer: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_data_view.clone(), "buffer"))?;
            desc.get("get")?
        };
        let data_view_get_byte_offset: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_data_view.clone(), "byteOffset"))?;
            desc.get("get")?
        };
        let data_view_get_byte_length: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_data_view.clone(), "byteLength"))?;
            desc.get("get")?
        };

        // %TypedArray%.prototype accessors (parent of Uint8Array.prototype).
        let prototype_uint8array: Object = constructor_uint8array.get(PredefinedAtom::Prototype)?;
        let object_get_prototype_of: Function = constructor_object.get("getPrototypeOf")?;
        let prototype_typed_array: Object =
            object_get_prototype_of.call((prototype_uint8array,))?;
        let typed_array_get_buffer: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_typed_array.clone(), "buffer"))?;
            desc.get("get")?
        };
        let typed_array_get_byte_offset: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_typed_array.clone(), "byteOffset"))?;
            desc.get("get")?
        };
        let typed_array_get_byte_length: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_typed_array.clone(), "byteLength"))?;
            desc.get("get")?
        };

        let typed_array_get_length: Function = {
            let desc: Object = function_get_own_property_descriptor
                .call((prototype_typed_array.clone(), "length"))?;
            desc.get("get")?
        };
        let typed_array_get_tag: Function = {
            let desc: Object = function_get_own_property_descriptor.call((
                prototype_typed_array,
                globals
                    .get::<_, Object>("Symbol")?
                    .get::<_, rquickjs::Symbol>("toStringTag")?,
            ))?;
            desc.get("get")?
        };

        let constructor_bool: Constructor = globals.get(PredefinedAtom::Boolean)?;

        let constructor_number: Constructor = globals.get(PredefinedAtom::Number)?;
        let function_parse_float: Function = constructor_number.get("parseFloat")?;
        let function_parse_int: Function = constructor_number.get("parseInt")?;

        let constructor_string: Constructor = globals.get(PredefinedAtom::String)?;

        Ok(Self {
            constructor_map,
            constructor_set,
            constructor_date,
            constructor_proxy,
            constructor_error,
            constructor_type_error,
            constructor_range_error,
            constructor_eval_error,
            constructor_reference_error,
            constructor_syntax_error,
            constructor_uri_error,
            constructor_regexp,
            constructor_uint8array,
            constructor_array_buffer: constructor_arraybuffer,
            constructor_data_view,
            constructor_object,
            constructor_bool,
            constructor_number,
            constructor_string,
            prototype_object,
            prototype_date,
            prototype_regexp,
            prototype_set,
            prototype_map,
            prototype_error,
            prototype_data_view,
            function_date_get_time,
            function_array_from,
            function_to_string,
            function_bigint,
            function_map_entries,
            function_map_set,
            function_set_values,
            function_set_add,
            function_regexp_parts,
            function_own_keys,
            custom_promisify_args: rquickjs::Symbol::with_description(
                ctx.clone(),
                "customPromisifyArgs",
            )?,
            function_format_primitive,
            function_array_buffer_is_view,
            function_array_buffer_transfer,
            function_get_own_property_descriptor,
            function_parse_float,
            function_parse_int,
            data_view_get_buffer,
            data_view_get_byte_offset,
            data_view_get_byte_length,
            typed_array_get_buffer,
            typed_array_get_byte_offset,
            typed_array_get_byte_length,
            typed_array_get_tag,
            typed_array_get_length,
        })
    }
}

/// Web IDL record conversion visits keys (including symbols) in ownKeys
/// order, then checks each descriptor immediately before reading its value.
/// A bulk enumerable-keys query loses symbols and observable proxy ordering.
pub fn for_each_record_key<'js>(
    object: &Object<'js>,
    mut visit: impl FnMut(rquickjs::Value<'js>) -> Result<()>,
) -> Result<()> {
    let primordials = BasePrimordials::get(object.ctx())?;
    let own_keys = primordials.function_own_keys.clone();
    let descriptor = primordials.function_get_own_property_descriptor.clone();
    drop(primordials);
    let keys: rquickjs::Array = own_keys.call((object.clone(),))?;
    for key in keys.iter::<rquickjs::Value>() {
        let key = key?;
        let desc: Option<Object> = descriptor.call((object.clone(), key.clone()))?;
        if let Some(desc) = desc {
            if desc.get::<_, bool>("enumerable")? {
                visit(key)?;
            }
        }
    }
    Ok(())
}
