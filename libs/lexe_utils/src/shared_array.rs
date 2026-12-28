//! Shared arrays are sparse, fixed-length objects. No QuickJS values cross
//! isolate boundaries. A single lock orders reads, writes and compareExchange.
//! Conversions, JS allocation and callbacks always happen outside this lock.
use crate::clone_wire::{register_native_codec, NativeCloneCodec};
use rquickjs::{
    class::{Trace, Tracer},
    function::{Func, Rest},
    qjs, Class, Ctx, Error, Exception, Function, IntoJs, JsLifetime, Result, Value,
};
use std::{
    any::Any,
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex, Weak},
};

#[derive(Clone, Default, PartialEq)]
enum Slot {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Number(u64), // SameValue distinguishes signed zeros and equates NaNs.
    String(Arc<[u16]>),
    Array(u64),
}

struct Array {
    root: Weak<Lease>,
    len: u32,
    values: HashMap<u32, Slot>,
}

// Both live wrappers and in-flight structured clones own a lease. Indexed
// references use IDs instead of Arcs so self- and mutual cycles are collectable.
struct Lease {
    id: u64,
    len: u32,
}

#[derive(Default)]
struct Registry {
    next: u64,
    edges: usize,
    arrays: HashMap<u64, Array>,
}

static ARRAYS: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

impl Registry {
    fn create(&mut self, len: u32) -> Arc<Lease> {
        self.next += 1;
        let id = self.next;
        let root = Arc::new(Lease { id, len });
        self.arrays.insert(
            id,
            Array {
                root: Arc::downgrade(&root),
                len,
                values: HashMap::new(),
            },
        );
        root
    }

    fn pin(&mut self, id: u64) -> Arc<Lease> {
        let array = self
            .arrays
            .get_mut(&id)
            .expect("live shared array reference");
        array.root.upgrade().unwrap_or_else(|| {
            let root = Arc::new(Lease { id, len: array.len });
            array.root = Arc::downgrade(&root);
            root
        })
    }

    fn collect(&mut self) {
        let mut queue: Vec<_> = self
            .arrays
            .iter()
            .filter_map(|(id, array)| (array.root.strong_count() != 0).then_some(*id))
            .collect();
        let mut live = HashSet::new();
        let mut edges = 0;
        while let Some(id) = queue.pop() {
            if live.insert(id) {
                for value in self.arrays[&id].values.values() {
                    if let Slot::Array(target) = value {
                        edges += 1;
                        queue.push(*target);
                    }
                }
            }
        }
        self.arrays.retain(|id, _| live.contains(id));
        self.edges = edges;
    }

    fn access(
        &mut self,
        id: u64,
        index: u32,
        new: Option<Slot>,
        expected: Option<Slot>,
        read: bool,
    ) -> (Slot, Option<Arc<Lease>>) {
        let old = self.arrays[&id]
            .values
            .get(&index)
            .cloned()
            .unwrap_or_default();
        let root = match old {
            Slot::Array(target) if read => Some(self.pin(target)),
            _ => None,
        };
        if let Some(value) = new.filter(|_| expected.is_none_or(|v| v == old)) {
            let array = self.arrays.get_mut(&id).unwrap();
            if matches!(value, Slot::Array(_)) {
                self.edges += 1;
            }
            if value == Slot::Undefined {
                array.values.remove(&index);
            } else {
                array.values.insert(index, value);
            }
            if let Slot::Array(previous) = old {
                self.edges -= 1;
                if self.arrays[&previous].root.strong_count() == 0 {
                    self.collect();
                }
            }
        }
        (old, root)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut registry = ARRAYS.lock().unwrap();
        if registry.edges > 0 {
            registry.collect();
        } else if registry
            .arrays
            .get(&self.id)
            .is_some_and(|a| a.root.strong_count() == 0)
        {
            registry.arrays.remove(&self.id);
        }
    }
}

#[derive(JsLifetime)]
#[rquickjs::class]
struct Owner {
    root: Arc<Lease>,
}

impl<'js> Trace<'js> for Owner {
    fn trace<'a>(&self, _: Tracer<'a, 'js>) {}
}

fn owner<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<Arc<Lease>> {
    // The native class check cannot observe user properties or proxy traps.
    let raw = unsafe { qjs::JS_SharedArrayOwner(ctx.as_raw().as_ptr(), value.as_raw()) };
    if unsafe { qjs::JS_IsUndefined(raw) } {
        return None;
    }
    let value = unsafe { Value::from_raw(ctx.clone(), raw) };
    let holder = Class::<Owner>::from_value(&value).ok()?;
    let root = holder.borrow().root.clone();
    Some(root)
}

fn wrapper<'js>(ctx: &Ctx<'js>, root: Arc<Lease>, fresh: bool) -> Result<Value<'js>> {
    let raw = ctx.as_raw().as_ptr();
    if !fresh {
        let old = unsafe { qjs::JS_FindSharedArrayObject(raw, root.id) };
        if !unsafe { qjs::JS_IsUndefined(old) } {
            return Ok(unsafe { Value::from_raw(ctx.clone(), old) });
        }
    }
    let (id, len) = (root.id, root.len);
    let holder = Class::instance(ctx.clone(), Owner { root })?;
    let callback = Function::new(ctx.clone(), access)?;
    let obj = unsafe {
        qjs::JS_NewSharedArrayObject(
            raw,
            id,
            len,
            holder.as_value().as_raw(),
            callback.as_value().as_raw(),
        )
    };
    if unsafe { qjs::JS_IsException(obj) } {
        return Err(Error::Exception);
    }
    Ok(unsafe { Value::from_raw(ctx.clone(), obj) })
}

fn slot<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Slot> {
    if value.is_undefined() {
        return Ok(Slot::Undefined);
    }
    if value.is_null() {
        return Ok(Slot::Null);
    }
    if let Some(b) = value.as_bool() {
        return Ok(Slot::Bool(b));
    }
    if let Some(n) = value.as_number() {
        return Ok(Slot::Number(
            if n.is_nan() { f64::NAN } else { n }.to_bits(),
        ));
    }
    if value.is_string() {
        // Preserve all UTF-16 code units, including isolated surrogates.
        let raw = ctx.as_raw().as_ptr();
        let mut size = 0;
        let ptr = unsafe { qjs::JS_ToCStringLenUTF16(raw, &mut size, value.as_raw()) };
        if ptr.is_null() {
            return Err(Error::Exception);
        }
        let text = Arc::from(unsafe { std::slice::from_raw_parts(ptr, size as usize) });
        unsafe { qjs::JS_FreeCStringUTF16(raw, ptr) };
        return Ok(Slot::String(text));
    }
    if let Some(handle) = owner(ctx, value) {
        return Ok(Slot::Array(handle.id));
    }
    Err(Exception::throw_type(ctx, "Value cannot be shared"))
}

// Empty arguments load, one stores, two exchange, three compare/exchange.
// The second argument of exchange is a placeholder, avoiding coercion of
// ordinary values or temporary arrays in hot indexed property accesses.
fn access<'js>(
    ctx: Ctx<'js>,
    object: Value<'js>,
    index: u32,
    args: Rest<Value<'js>>,
) -> Result<Value<'js>> {
    let handle =
        owner(&ctx, &object).ok_or_else(|| Exception::throw_type(&ctx, "Expected SharedArray"))?;
    if index >= handle.len {
        return Err(Exception::throw_type(&ctx, "SharedArray has fixed layout"));
    }
    let new = args.0.first().map(|v| slot(&ctx, v)).transpose()?;
    let expected = args.0.get(2).map(|v| slot(&ctx, v)).transpose()?;
    let read = args.0.len() != 1;
    let (old, lease) = ARRAYS
        .lock()
        .unwrap()
        .access(handle.id, index, new, expected, read);
    if !read {
        return Ok(Value::new_undefined(ctx));
    }
    match old {
        Slot::Undefined => Ok(Value::new_undefined(ctx)),
        Slot::Null => Ok(Value::new_null(ctx)),
        Slot::Bool(b) => b.into_js(&ctx),
        Slot::Number(n) => f64::from_bits(n).into_js(&ctx),
        Slot::String(text) => {
            let value = unsafe {
                qjs::JS_NewStringUTF16(ctx.as_raw().as_ptr(), text.as_ptr(), text.len() as _)
            };
            if unsafe { qjs::JS_IsException(value) } {
                return Err(Error::Exception);
            }
            Ok(unsafe { Value::from_raw(ctx, value) })
        },
        Slot::Array(_) => wrapper(&ctx, lease.unwrap(), false),
    }
}

type Handle = Arc<dyn Any + Send + Sync>;

fn extract<'js>(ctx: &Ctx<'js>, value: &Value<'js>, _: bool) -> Result<Option<Handle>> {
    Ok(owner(ctx, value).map(|root| root as Handle))
}

fn rebuild<'js>(ctx: &Ctx<'js>, handle: &Handle) -> Result<Option<Value<'js>>> {
    let Ok(root) = handle.clone().downcast::<Lease>() else {
        return Ok(None);
    };
    wrapper(ctx, root, false).map(Some)
}

fn create(ctx: Ctx<'_>, length: u32) -> Result<Value<'_>> {
    let root = ARRAYS.lock().unwrap().create(length);
    wrapper(&ctx, root, true)
}

fn is_shared<'js>(ctx: Ctx<'js>, value: Value<'js>) -> bool {
    owner(&ctx, &value).is_some()
}

pub fn install(ctx: &Ctx<'_>) -> Result<()> {
    register_native_codec(NativeCloneCodec {
        name: "SharedArray",
        transfer_only: false,
        try_extract: extract,
        try_rebuild: rebuild,
    });
    ctx.eval::<Function, _>(include_str!("shared_array.js"))?
        .call((
            Func::from(create),
            Func::from(is_shared),
            Func::from(access),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_keeps_a_cycle_alive_until_its_last_lease_drops() {
        let a = ARRAYS.lock().unwrap().create(1);
        let b = ARRAYS.lock().unwrap().create(1);
        let (left, right) = (a.id, b.id);
        {
            let mut arrays = ARRAYS.lock().unwrap();
            arrays.access(left, 0, Some(Slot::Array(right)), None, false);
            arrays.access(right, 0, Some(Slot::Array(left)), None, false);
        }
        let message = a.clone();
        drop((a, b));
        assert!(ARRAYS.lock().unwrap().arrays.contains_key(&right));
        let revived = ARRAYS.lock().unwrap().pin(right);
        drop(message);
        assert!(ARRAYS.lock().unwrap().arrays.contains_key(&left));
        drop(revived);
        let registry = ARRAYS.lock().unwrap();
        assert!(!registry.arrays.contains_key(&left));
        assert!(!registry.arrays.contains_key(&right));
    }
}
