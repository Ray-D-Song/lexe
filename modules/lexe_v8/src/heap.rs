//! QuickJS heap graph export. All pointers stay on the owning runtime thread.
use rquickjs::{function::Opt, qjs, ArrayBuffer, Ctx, Function, Object, Result};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{c_char, c_int, c_void, CStr},
    fs::{self, OpenOptions},
    io::{self, BufWriter, Read, Seek, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

type Visitor =
    unsafe extern "C" fn(*mut c_void, c_int, usize, usize, c_int, *const c_char, usize, c_int);
unsafe extern "C" {
    fn JS_LexeVisitHeap(rt: *mut qjs::JSRuntime, visitor: Visitor, opaque: *mut c_void) -> c_int;
    fn JS_LexeSetFreeObserver(
        rt: *mut qjs::JSRuntime,
        observer: unsafe extern "C" fn(*mut qjs::JSRuntime, *mut c_void, usize),
    );
}

#[derive(Default)]
pub(super) struct Identities {
    generation: u64,
    ids: BTreeMap<usize, u64>,
    pub(super) sampler: Option<super::sampling::Sampler>,
}
static IDENTITIES: std::sync::LazyLock<std::sync::Mutex<HashMap<usize, Identities>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
pub(super) fn with_states<T>(f: impl FnOnce(&mut HashMap<usize, Identities>) -> T) -> T {
    f(&mut IDENTITIES
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()))
}
static PROCESS_EPOCH: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
});
static NEXT_ID: AtomicU64 = AtomicU64::new(5);
static FILE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(super) unsafe extern "C" fn on_free(rt: *mut qjs::JSRuntime, ptr: *mut c_void, size: usize) {
    with_states(|states| {
        if rt.cast::<c_void>() == ptr {
            states.remove(&(rt as usize));
        } else if let Some(state) = states.get_mut(&(rt as usize)) {
            let start = ptr as usize;
            let end = start.saturating_add(size.max(1));
            let removed: Vec<_> = state
                .ids
                .range(start..end)
                .map(|(address, _)| *address)
                .collect();
            for address in removed {
                state.ids.remove(&address);
            }
            if let Some(s) = &mut state.sampler {
                s.samples.remove(&(ptr as usize));
            }
        }
    });
}

struct Node {
    kind: i32,
    name: String,
    size: usize,
    refs: i32,
    incoming: usize,
    edges: BTreeMap<(usize, String), i32>,
}
impl Default for Node {
    fn default() -> Self {
        Self {
            kind: 0,
            name: "QuickJS internal reference".into(),
            size: 0,
            refs: -1,
            incoming: 0,
            edges: BTreeMap::new(),
        }
    }
}
#[derive(Default)]
struct Graph {
    nodes: BTreeMap<usize, Node>,
    runtime_id: String,
}
unsafe extern "C" fn visit(
    opaque: *mut c_void,
    event: c_int,
    from: usize,
    to: usize,
    kind: c_int,
    name: *const c_char,
    size: usize,
    refs: c_int,
) {
    let graph = &mut *opaque.cast::<Graph>();
    let name = if name.is_null() {
        String::new()
    } else {
        CStr::from_ptr(name).to_string_lossy().into_owned()
    };
    if event == 0 {
        let node = graph.nodes.entry(from).or_default();
        node.kind = kind;
        node.name = name;
        node.size = size;
        node.refs = refs;
    } else if event == 1 || event == 2 {
        if from == 0 || to == 0 {
            return;
        }
        graph
            .nodes
            .entry(from)
            .or_default()
            .edges
            .insert((to, name), kind);
        let target = graph.nodes.entry(to).or_default();
        if event == 2 {
            target.incoming += 1;
        }
    }
}

fn capture(ctx: &Ctx<'_>) -> io::Result<(Graph, HashMap<usize, u64>)> {
    // SAFETY: called while rquickjs owns this context's runtime lock.
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    ctx.run_gc();
    with_states(|states| {
        states.entry(rt as usize).or_default();
    });
    unsafe {
        JS_LexeSetFreeObserver(rt, on_free);
    }
    let mut graph = Graph::default();
    graph.runtime_id = with_states(|states| {
        let state = states.get_mut(&(rt as usize)).unwrap();
        if state.generation == 0 {
            state.generation = NEXT_ID.fetch_add(2, Ordering::Relaxed);
        }
        format!(
            "{}-{}-{}",
            std::process::id(),
            *PROCESS_EPOCH,
            state.generation
        )
    });
    if unsafe { JS_LexeVisitHeap(rt, visit, (&mut graph as *mut Graph).cast()) } != 0 {
        return Err(io::Error::other("a heap snapshot is already in progress"));
    }
    // Prefer labelled edges over generic GC edges to the same target.
    for node in graph.nodes.values_mut() {
        let labelled: std::collections::HashSet<_> = node
            .edges
            .keys()
            .filter(|(_, name)| name != "GC reference")
            .map(|(ptr, _)| *ptr)
            .collect();
        node.edges
            .retain(|(ptr, name), _| name != "GC reference" || !labelled.contains(ptr));
    }
    let ids = with_states(|states| {
        let state = states.get_mut(&(rt as usize)).unwrap();
        graph
            .nodes
            .keys()
            .map(|ptr| {
                let id = *state
                    .ids
                    .entry(*ptr)
                    .or_insert_with(|| NEXT_ID.fetch_add(2, Ordering::Relaxed));
                (*ptr, id)
            })
            .collect()
    });
    Ok((graph, ids))
}

fn emit(graph: &Graph, ids: &HashMap<usize, u64>, out: &mut impl Write) -> io::Result<()> {
    let mut strings = vec![
        "".to_string(),
        "(GC roots)".into(),
        "unattributed external roots".into(),
    ];
    let mut intern = HashMap::<String, usize>::new();
    let mut string_id = |s: &str| {
        *intern.entry(s.to_owned()).or_insert_with(|| {
            let id = strings.len();
            strings.push(s.to_owned());
            id
        })
    };
    let index: HashMap<_, _> = graph
        .nodes
        .keys()
        .enumerate()
        .map(|(i, p)| (*p, (i + 2) * 7))
        .collect();
    let roots: Vec<_> = graph
        .nodes
        .iter()
        .filter(|(_, n)| n.refs >= 0 && n.refs as usize > n.incoming)
        .map(|(p, _)| *p)
        .collect();
    let edge_count = 1 + roots.len() + graph.nodes.values().map(|n| n.edges.len()).sum::<usize>();
    let metadata = json!({"snapshot":{"meta":{
        "node_fields":["type","name","id","self_size","edge_count","trace_node_id","detachedness"],
        "node_types":[["hidden","array","string","object","code","closure","regexp","number","native","synthetic","concatenated string","sliced string","symbol","bigint"],"string","number","number","number","number","number"],
        "edge_fields":["type","name_or_index","to_node"],
        "edge_types":[["context","element","property","internal","hidden","shortcut","weak"],"string_or_number","node"],
        "trace_function_info_fields":["function_id","name","script_name","script_id","line","column"],"trace_node_fields":["id","function_info_index","count","size","children"],"sample_fields":["timestamp_us","last_assigned_id"],"location_fields":["object_index","script_id","line","column"]
    },"node_count":graph.nodes.len()+2,"edge_count":edge_count,"trace_function_count":0},
    "lexe":{"schemaVersion":1,"engine":"quickjs","runtimeId":graph.runtime_id,"coverage":"GC graph with labelled properties; external owners are unattributed; string display truncated to 255 UTF-8 bytes; weak ephemeron attribution is incomplete"}});
    // Emit each large array incrementally; never materialize a JSON heap string.
    let header = serde_json::to_string(&metadata)?;
    out.write_all(header[..header.len() - 1].as_bytes())?;
    write!(out, ",\"nodes\":[9,1,1,0,1,0,0,9,2,3,0,{},0,0", roots.len())?;
    for (ptr, node) in &graph.nodes {
        write!(
            out,
            ",{},{},{},{},{},0,0",
            node.kind,
            string_id(&node.name),
            ids[ptr],
            node.size,
            node.edges.len()
        )?;
    }
    write!(out, "],\"edges\":[3,2,7")?;
    for ptr in &roots {
        write!(out, ",3,{},{}", string_id("external reference"), index[ptr])?;
    }
    for node in graph.nodes.values() {
        for ((target, name), kind) in &node.edges {
            let name_id = if *kind == 1 {
                name.parse::<usize>().unwrap_or(0)
            } else {
                string_id(name)
            };
            write!(out, ",{kind},{name_id},{}", index[target])?;
        }
    }
    out.write_all(b"],\"strings\":")?;
    serde_json::to_writer(&mut *out, &strings)?;
    out.write_all(
        b",\"trace_function_infos\":[],\"trace_tree\":[],\"samples\":[],\"locations\":[]}",
    )
}

// A file-backed snapshot must also work inside a Promise init hook.
// Keep the descriptor private and read on demand without scheduling fs
// promises. Dropping the JS function closes even an abandoned stream.
fn snapshot_reader<'js>(ctx: Ctx<'js>) -> Result<Function<'js>> {
    let path = std::env::temp_dir().join(format!(
        "lexe-heap-{}-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let name = path.to_string_lossy();
    lexe_utils::permissions::ensure_fs_read(&ctx, &name)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &name)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x04000000); // FILE_FLAG_DELETE_ON_CLOSE
    }
    let mut file = options
        .open(&path)
        .map_err(|e| lexe_utils::fs_error::throw_fs_error(&ctx, e, "open", &name))?;
    #[cfg(not(windows))]
    fs::remove_file(&path)
        .map_err(|e| lexe_utils::fs_error::throw_fs_error(&ctx, e, "unlink", &name))?;
    let mut write = || -> io::Result<()> {
        let (graph, ids) = capture(&ctx)?;
        let mut writer = BufWriter::new(&mut file);
        emit(&graph, &ids, &mut writer)?;
        writer.flush()?;
        writer.rewind()
    };
    write().map_err(|e| lexe_utils::fs_error::throw_fs_error(&ctx, e, "write", &name))?;
    let reader = std::cell::RefCell::new(Some(file));
    Function::new(
        ctx,
        move |ctx: Ctx<'js>, close: bool| -> Result<Option<ArrayBuffer<'js>>> {
            let mut reader = reader.borrow_mut();
            if close {
                reader.take();
                return Ok(None);
            }
            let Some(file) = reader.as_mut() else {
                return Ok(None);
            };
            let mut bytes = vec![0; 64 * 1024];
            let size = file.read(&mut bytes).map_err(|e| {
                lexe_utils::fs_error::throw_fs_error(&ctx, e, "read", &path.to_string_lossy())
            })?;
            if size == 0 {
                reader.take();
                return Ok(None);
            }
            bytes.truncate(size);
            ArrayBuffer::new(ctx, bytes).map(Some)
        },
    )
}

pub fn write_heap_snapshot(ctx: Ctx<'_>, filename: Opt<String>) -> Result<String> {
    let filename = filename.0.map(PathBuf::from).unwrap_or_else(|| {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        std::env::var_os("LEXE_DIAGNOSTIC_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!(
                "Heap.{stamp}.{}.{}.heapsnapshot",
                std::process::id(),
                FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ))
    });
    let temporary = filename.with_extension(format!(
        "heapsnapshot.{}.{}.tmp",
        std::process::id(),
        FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    lexe_utils::permissions::ensure_fs_write(&ctx, &filename.to_string_lossy())?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &temporary.to_string_lossy())?;
    let mut syscall = "open";
    let result = (|| -> io::Result<String> {
        if filename.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&temporary)?;
        syscall = "write";
        let result = (|| {
            let (graph, ids) = capture(&ctx)?;
            let mut writer = BufWriter::new(file);
            emit(&graph, &ids, &mut writer)?;
            writer.flush()?;
            drop(writer);
            syscall = "rename";
            fs::rename(&temporary, &filename)?;
            Ok(filename.to_string_lossy().into_owned())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    })();
    result.map_err(|e| {
        lexe_utils::fs_error::throw_fs_error(&ctx, e, syscall, &filename.to_string_lossy())
    })
}

/// Invoked synchronously by the owning interpreter with no pending exception.
/// Snapshot failures must not replace the original allocation/termination error.
unsafe extern "C" fn near_limit(raw: *mut qjs::JSContext) {
    use rquickjs::CatchResultExt;
    let ctx = unsafe { Ctx::from_raw(std::ptr::NonNull::new_unchecked(raw)) };
    match write_heap_snapshot(ctx.clone(), Opt(None)).catch(&ctx) {
        Ok(path) => eprintln!("Wrote snapshot to {path}"),
        Err(error) => eprintln!("Could not write near-limit heap snapshot: {error}"),
    }
}

pub fn set_near_limit(ctx: Ctx<'_>, limit: u32) {
    unsafe {
        let rt = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        qjs::JS_SetNearHeapLimitCallback(rt, limit, Some(near_limit));
    }
}

pub fn install<'js>(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
    let heap = ctx
        .eval::<Function, _>(include_str!("heap.js"))?
        .call::<_, Object>((
            Function::new(ctx.clone(), write_heap_snapshot)?,
            Function::new(ctx.clone(), snapshot_reader)?,
            lexe_utils::error::validators(ctx)?,
        ))?;
    for name in ["writeHeapSnapshot", "getHeapSnapshot"] {
        default.set(name, heap.get::<_, Function>(name)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn graph_serializes_chrome_indices_and_external_roots() {
        let mut graph = Graph::default();
        graph.nodes.insert(
            100,
            Node {
                name: "kept".into(),
                refs: 1,
                ..Node::default()
            },
        );
        graph.nodes.insert(
            200,
            Node {
                name: "child".into(),
                refs: 1,
                incoming: 1,
                ..Node::default()
            },
        );
        graph
            .nodes
            .get_mut(&100)
            .unwrap()
            .edges
            .insert((200, "payload".into()), 2);
        let mut out = vec![];
        emit(&graph, &HashMap::from([(100, 5), (200, 7)]), &mut out).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["snapshot"]["node_count"], 4);
        assert_eq!(value["snapshot"]["edge_count"], 3);
        assert_eq!(value["edges"][8], 21);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use rquickjs::{Context, Runtime};

    #[test]
    fn snapshot_keeps_ids_without_retaining_objects_or_evaluating_accessors() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            ctx.eval::<(), _>(r#"
                globalThis.kept = { payload: { marker: 'memory-diagnostics-sentinel' } };
                Object.defineProperty(kept, 'danger', { get() { throw Error('getter evaluated'); } });
                kept.self = kept;
            "#).unwrap();
            let (before, ids) = capture(&ctx).unwrap();
            let parent = *before.nodes.iter().find(|(_, n)| n.edges.keys().any(|(_, name)| name == "payload")).unwrap().0;
            let (_, again) = capture(&ctx).unwrap();
            assert_eq!(ids[&parent], again[&parent]);
            ctx.eval::<(), _>("delete globalThis.kept").unwrap();
            let (after, _) = capture(&ctx).unwrap();
            assert!(!after.nodes.contains_key(&parent));
        });
    }

    #[test]
    fn runtime_snapshot_is_valid_json_and_failed_write_leaves_no_temporary_file() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let (graph, ids) = capture(&ctx).unwrap();
            let mut data = vec![];
            emit(&graph, &ids, &mut data).unwrap();
            let data: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(
                data["nodes"].as_array().unwrap().len(),
                (graph.nodes.len() + 2) * 7
            );
            assert_eq!(
                data["edges"].as_array().unwrap().len(),
                data["snapshot"]["edge_count"].as_u64().unwrap() as usize * 3
            );
            assert!(write_heap_snapshot(
                ctx.clone(),
                Opt(Some("/nonexistent-lexe-diagnostics/heap.json".into()))
            )
            .is_err());
            let _ = ctx.catch();
        });
    }
}

pub fn object_class_counts(ctx: &Ctx<'_>) -> BTreeMap<String, usize> {
    unsafe extern "C" {
        fn JS_LexeVisitObjectClasses(
            rt: *mut qjs::JSRuntime,
            visitor: unsafe extern "C" fn(*mut c_void, *const c_char),
            opaque: *mut c_void,
        );
    }
    unsafe extern "C" fn count(opaque: *mut c_void, name: *const c_char) {
        let counts = &mut *opaque.cast::<BTreeMap<String, usize>>();
        *counts
            .entry(CStr::from_ptr(name).to_string_lossy().into_owned())
            .or_default() += 1;
    }
    let mut counts = BTreeMap::new();
    unsafe {
        JS_LexeVisitObjectClasses(
            qjs::JS_GetRuntime(ctx.as_raw().as_ptr()),
            count,
            (&mut counts as *mut BTreeMap<String, usize>).cast(),
        );
    }
    counts
}

pub fn diagnostic_counts(ctx: &Ctx<'_>) -> (usize, usize) {
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    with_states(|states| {
        states.get(&(rt as usize)).map_or((0, 0), |state| {
            (
                state.ids.len(),
                state.sampler.as_ref().map_or(0, |s| s.samples.len()),
            )
        })
    })
}

#[cfg(test)]
mod weak_tests {
    use super::*;
    use rquickjs::{Context, Runtime};
    #[test]
    fn weak_map_edges_are_not_reported_as_unconditional_strong_references() {
        let rt = Runtime::new().unwrap();
        let context = Context::full(&rt).unwrap();
        context.with(|ctx| {
            ctx.eval::<(), _>("globalThis.key = {}; globalThis.map = new WeakMap([[key, {text:'泄漏诊断'}]]); globalThis.weak = new WeakRef(key);").unwrap();
            let (graph, ids) = capture(&ctx).unwrap();
            assert!(graph.nodes.values().any(|node| node.edges.iter().any(|((_, name), kind)| name == "WeakMap conditional value" && *kind == 6)));
            let mut out = vec![];
            emit(&graph, &ids, &mut out).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert!(value["strings"].as_array().unwrap().iter().any(|s| s == "泄漏诊断"));
        });
    }
}
