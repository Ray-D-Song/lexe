//! Lexe's explicit diagnostic API. Capabilities describe coverage, not promises.
use crate::{heap, sampling};
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Ctx, Function, Object, Result,
};

pub fn capabilities(ctx: Ctx<'_>) -> Result<Object<'_>> {
    ctx.json_parse(r#"{"schemaVersion":1,"engine":"quickjs","heapSnapshot":true,"heapSampling":true,"remoteInspector":false,"nativeAllocationSampling":false,"resourceOwnership":false,"completeWeakGraph":false}"#)?.into_object().ok_or(rquickjs::Error::Unknown)
}
pub fn collect_garbage(ctx: Ctx<'_>) {
    ctx.run_gc();
}
pub fn memory_stats(ctx: Ctx<'_>) -> Result<Object<'_>> {
    let stats = Object::new(ctx.clone())?;
    stats.set("schemaVersion", 1)?;
    stats.set("quickjs", crate::get_heap_statistics(ctx.clone())?)?;
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(rss) = status.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")
                .and_then(|v| v.split_whitespace().next())
                .and_then(|v| v.parse::<u64>().ok())
        }) {
            stats.set("rss", rss * 1024)?;
        }
    }
    let objects = Object::new(ctx.clone())?;
    for (name, count) in heap::object_class_counts(&ctx) {
        objects.set(name, count)?;
    }
    stats.set("objectsByClass", objects)?;
    let (ids, samples) = heap::diagnostic_counts(&ctx);
    let diagnostics = Object::new(ctx.clone())?;
    diagnostics.set("trackedObjectIds", ids)?;
    diagnostics.set("sampledAllocations", samples)?;
    stats.set("diagnostics", diagnostics)?;
    #[cfg(target_os = "linux")]
    {
        let resources = Object::new(ctx.clone())?;
        let mut sockets = 0;
        let mut descriptors = 0;
        let own_fd_dir = std::path::PathBuf::from(format!("/proc/{}/fd", std::process::id()));
        if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
            for entry in entries.flatten() {
                if let Ok(target) = std::fs::read_link(entry.path()) {
                    if target == own_fd_dir {
                        continue;
                    }
                    descriptors += 1;
                    if target.to_string_lossy().starts_with("socket:[") {
                        sockets += 1;
                    }
                }
            }
            resources.set("fileDescriptors", descriptors)?;
            resources.set("socketDescriptors", sockets)?;
            stats.set("linuxResources", resources)?;
        }
    }
    Ok(stats)
}
pub struct DiagnosticsModule;
impl ModuleDef for DiagnosticsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "capabilities",
            "collectGarbage",
            "getMemoryStats",
            "writeHeapSnapshot",
            "getHeapSnapshot",
            "startHeapSampling",
            "getHeapSamplingProfile",
            "stopHeapSampling",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            default.set("capabilities", Func::from(capabilities))?;
            default.set("collectGarbage", Func::from(collect_garbage))?;
            default.set("getMemoryStats", Func::from(memory_stats))?;
            default.set("writeHeapSnapshot", Func::from(heap::write_heap_snapshot))?;
            default.set(
                "getHeapSnapshot",
                ctx.eval::<Function, _>(heap::SNAPSHOT_STREAM_FACTORY)?
                    .call::<_, Function>((Function::new(
                        ctx.clone(),
                        heap::write_heap_snapshot,
                    )?,))?,
            )?;
            default.set("startHeapSampling", Func::from(sampling::start))?;
            default.set("getHeapSamplingProfile", Func::from(sampling::get))?;
            default.set("stopHeapSampling", Func::from(sampling::stop))?;
            Ok(())
        })
    }
}
impl From<DiagnosticsModule> for ModuleInfo<DiagnosticsModule> {
    fn from(module: DiagnosticsModule) -> Self {
        Self {
            name: "lexe:diagnostics",
            module,
        }
    }
}
