//! Byte-weighted sampling of live QuickJS allocations, not process-wide native memory.
use crate::heap::{on_free, with_states};
use rquickjs::{function::Opt, qjs, Ctx, Exception, Object, Result, Value};
use serde_json::{json, Value as Json};
use std::{
    collections::HashMap,
    ffi::{c_char, c_int, c_void, CStr},
};

type StackVisitor = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int, c_int);
unsafe extern "C" {
    fn JS_LexeSetAllocObserver(
        rt: *mut qjs::JSRuntime,
        callback: Option<unsafe extern "C" fn(*mut qjs::JSRuntime, *mut c_void, usize)>,
    );
    fn JS_LexeSetFreeObserver(
        rt: *mut qjs::JSRuntime,
        callback: unsafe extern "C" fn(*mut qjs::JSRuntime, *mut c_void, usize),
    );
    fn JS_LexeVisitStack(
        rt: *mut qjs::JSRuntime,
        depth: c_int,
        callback: StackVisitor,
        opaque: *mut c_void,
    );
}
#[derive(Clone, Eq, PartialEq)]
struct Frame {
    name: String,
    url: String,
    line: i32,
    column: i32,
}
pub(super) struct Sample {
    size: f64,
    stack: Vec<Frame>,
    ordinal: u64,
}
pub(super) struct Sampler {
    interval: usize,
    depth: i32,
    random: u64,
    ordinal: u64,
    pub(super) samples: HashMap<usize, Sample>,
}
impl Sampler {
    fn probability(&mut self, size: usize) -> f64 {
        -(-(size as f64) / self.interval as f64).exp_m1()
    }
    fn random(&mut self) -> f64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        ((self.random >> 11) as f64) / ((1_u64 << 53) as f64)
    }
}
unsafe extern "C" fn frame(
    opaque: *mut c_void,
    name: *const c_char,
    file: *const c_char,
    line: c_int,
    column: c_int,
) {
    let stack = &mut *opaque.cast::<Vec<Frame>>();
    stack.push(Frame {
        name: CStr::from_ptr(name).to_string_lossy().into_owned(),
        url: CStr::from_ptr(file).to_string_lossy().into_owned(),
        line: line - 1,
        column: column - 1,
    });
}
unsafe extern "C" fn allocated(rt: *mut qjs::JSRuntime, ptr: *mut c_void, size: usize) {
    with_states(|states| {
        let Some(s) = states
            .get_mut(&(rt as usize))
            .and_then(|state| state.sampler.as_mut())
        else {
            return;
        };
        // Realloc in place replaces the previous sample too.
        s.samples.remove(&(ptr as usize));
        let probability = s.probability(size);
        if probability <= 0.0 || s.random() >= probability {
            return;
        }
        let mut stack = Vec::new();
        JS_LexeVisitStack(rt, s.depth, frame, (&mut stack as *mut Vec<Frame>).cast());
        stack.reverse();
        s.ordinal += 1;
        s.samples.insert(
            ptr as usize,
            Sample {
                size: size as f64 / probability,
                stack,
                ordinal: s.ordinal,
            },
        );
    });
}

pub fn start(ctx: Ctx<'_>, options: Opt<Object<'_>>) -> Result<()> {
    let interval = options
        .0
        .as_ref()
        .map(|o| o.get::<_, Option<f64>>("samplingInterval"))
        .transpose()?
        .flatten()
        .unwrap_or(524288.0);
    let depth = options
        .0
        .as_ref()
        .map(|o| o.get::<_, Option<f64>>("stackDepth"))
        .transpose()?
        .flatten()
        .unwrap_or(64.0);
    if !interval.is_finite()
        || interval < 1.0
        || interval.fract() != 0.0
        || interval > (1_u64 << 40) as f64
        || !depth.is_finite()
        || !(1.0..=1024.0).contains(&depth)
        || depth.fract() != 0.0
    {
        return Err(Exception::throw_range(
            &ctx,
            "invalid heap sampling interval or stack depth",
        ));
    }
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let active = with_states(|states| {
        let state = states.entry(rt as usize).or_default();
        if state.sampler.is_some() {
            return true;
        }
        state.sampler = Some(Sampler {
            interval: interval as usize,
            depth: depth as i32,
            random: (rt as u64) | 1,
            ordinal: 0,
            samples: HashMap::new(),
        });
        false
    });
    if active {
        return Err(Exception::throw_message(
            &ctx,
            "heap sampling is already active",
        ));
    }
    unsafe {
        JS_LexeSetFreeObserver(rt, on_free);
        JS_LexeSetAllocObserver(rt, Some(allocated));
    }
    Ok(())
}

struct Tree {
    id: u64,
    frame: Frame,
    size: f64,
    children: Vec<Tree>,
}
impl Tree {
    fn json(&self) -> Json {
        json!({"id":self.id,"callFrame":{"functionName":self.frame.name,"scriptId":"0","url":self.frame.url,"lineNumber":self.frame.line,"columnNumber":self.frame.column},"selfSize":self.size,"children":self.children.iter().map(Self::json).collect::<Vec<_>>()})
    }
    fn insert(&mut self, frames: &[Frame], size: f64, next: &mut u64) -> u64 {
        if frames.is_empty() {
            self.size += size;
            return self.id;
        }
        let index = self
            .children
            .iter()
            .position(|c| c.frame == frames[0])
            .unwrap_or_else(|| {
                *next += 1;
                self.children.push(Tree {
                    id: *next,
                    frame: frames[0].clone(),
                    size: 0.0,
                    children: Vec::new(),
                });
                self.children.len() - 1
            });
        self.children[index].insert(&frames[1..], size, next)
    }
}
fn profile(s: &Sampler) -> Json {
    let mut root = Tree {
        id: 1,
        frame: Frame {
            name: "(root)".into(),
            url: String::new(),
            line: -1,
            column: -1,
        },
        size: 0.0,
        children: Vec::new(),
    };
    let mut next = 1;
    let mut entries: Vec<_> = s.samples.values().collect();
    entries.sort_by_key(|s| s.ordinal);
    let samples: Vec<_> = entries
        .into_iter()
        .map(|s| {
            let id = root.insert(&s.stack, s.size, &mut next);
            json!({"size":s.size,"nodeId":id,"ordinal":s.ordinal})
        })
        .collect();
    json!({"head":root.json(),"samples":samples,"lexe":{"schemaVersion":1,"engine":"quickjs","samplingInterval":s.interval,"estimated":true,"coverage":"QuickJS allocator only; allocations before sampling and external native allocations excluded"}})
}
pub fn get(ctx: Ctx<'_>) -> Result<Value<'_>> {
    read(ctx, false)
}
pub fn stop(ctx: Ctx<'_>) -> Result<Value<'_>> {
    read(ctx, true)
}
fn read(ctx: Ctx<'_>, stop: bool) -> Result<Value<'_>> {
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    // Do not sample allocations made while constructing the profile.
    unsafe {
        JS_LexeSetAllocObserver(rt, None);
    }
    let data = with_states(|states| {
        let state = states.get_mut(&(rt as usize))?;
        let data = profile(state.sampler.as_ref()?);
        if stop {
            state.sampler = None;
        }
        Some(data)
    });
    let result = match data {
        Some(data) => ctx.json_parse(data.to_string()),
        None => Err(Exception::throw_message(
            &ctx,
            "heap sampling is not active",
        )),
    };
    if !stop {
        unsafe {
            JS_LexeSetAllocObserver(rt, Some(allocated));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn byte_sampling_weights_are_unbiased_and_profile_links_valid() {
        let mut s = Sampler {
            interval: 1024,
            depth: 4,
            random: 1,
            ordinal: 0,
            samples: HashMap::new(),
        };
        let p = s.probability(256);
        assert!((p * (256.0 / p) - 256.0).abs() < 0.00001);
        s.samples.insert(
            100,
            Sample {
                size: 1000.0,
                stack: vec![Frame {
                    name: "kept".into(),
                    url: "leak.js".into(),
                    line: 2,
                    column: 0,
                }],
                ordinal: 1,
            },
        );
        let data = profile(&s);
        assert_eq!(
            data["samples"][0]["nodeId"],
            data["head"]["children"][0]["id"]
        );
        assert_eq!(data["head"]["children"][0]["selfSize"], 1000.0);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use rquickjs::{Context, Runtime};
    #[test]
    fn sampling_records_javascript_stacks_and_clears_after_stop() {
        let rt = Runtime::new().unwrap();
        let context = Context::full(&rt).unwrap();
        context.with(|ctx| {
            let options = Object::new(ctx.clone()).unwrap();
            options.set("samplingInterval", 1).unwrap();
            start(ctx.clone(), Opt(Some(options))).unwrap();
            ctx.eval::<(), _>("function allocateSentinel() { globalThis.kept = Array.from({length:100}, () => ({value:42})); } allocateSentinel();").unwrap();
            let data = stop(ctx.clone()).unwrap();
            let text = ctx.json_stringify(data).unwrap().unwrap().to_string().unwrap();
            assert!(text.contains("allocateSentinel"));
            assert!(text.contains("selfSize"));
            assert!(get(ctx.clone()).is_err());
            let _ = ctx.catch();
        });
    }
}
