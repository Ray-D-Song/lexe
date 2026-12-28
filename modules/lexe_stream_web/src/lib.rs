use lexe_utils::{
    module::{export_default, ModuleInfo},
    primordials::{BasePrimordials, Primordial},
};
use queuing_strategy::{
    ByteLengthQueuingStrategy, CountQueuingStrategy, QueuingStrategyPrimordials,
};
use readable::{
    ReadableByteStreamController, ReadableStreamBYOBReader, ReadableStreamBYOBRequest,
    ReadableStreamDefaultController, ReadableStreamDefaultReader,
};
use rquickjs::{
    atom::PredefinedAtom,
    module::{Declarations, Exports, ModuleDef},
    object::Property,
    Class, Ctx, Object, Result,
};
use writable::{WritableStream, WritableStreamDefaultController, WritableStreamDefaultWriter};

use crate::{
    readable::{ArrayConstructorPrimordials, IteratorPrimordials},
    transform::{TransformStream, TransformStreamDefaultController},
    utils::promise::PromisePrimordials,
    writable::WritableStreamDefaultControllerPrimordials,
};

mod compression;
mod encoding;
mod observer;
mod queuing_strategy;
pub mod readable;
mod readable_writable_pair;
mod transfer;
mod transform;
pub mod utils;
mod writable;

fn locked_stream_error(ctx: &Ctx<'_>, kind: &str) -> rquickjs::Error {
    let error =
        rquickjs::Exception::throw_type(ctx, &format!("Invalid state: {kind}Stream is locked"));
    lexe_utils::error::with_code(ctx, error, "ERR_INVALID_STATE")
}

// Public API for creating streams from Rust
pub use readable::stream::tee_readable_stream;
pub use readable::stream::ReadableStream;
pub use readable::{
    readable_stream_default_controller_close_stream,
    readable_stream_default_controller_enqueue_value,
    readable_stream_default_controller_error_stream, ReadableStreamDefaultControllerClass,
};
pub use readable::{CancelAlgorithm, PullAlgorithm, ReadableStreamControllerClass, StartAlgorithm};
pub use readable::{NativePull, NativePullFn, NativePullResult};

/// Defines web streams, which are exposed through the "stream/web" Node import, and also at global scope.
/// Web streams consist of Readable, Writable, Transform, Encoding, and Compression streams.
///
/// https://developer.mozilla.org/en-US/docs/Web/API/Streams_API
///
/// # ReadableStream
/// ReadableStream knows how to 'pull' objects or bytes from an underlying source, generally a user-defined function or an [async] iterator.
/// A source enqueues data to the stream via a controller, either ReadableStreamDefaultController or a ReadableByteStreamController optionally for byte data.
/// The controller is created at stream initialisation and cannot change.
///
/// Data is read from the stream using a reader, which is obtained using stream.getReader(). A reader 'locks' the stream for reading, preventing
/// other readers from being created. When a reader is released with `reader.releaseLock()`, the stream goes back to having no reader and a new one can be created.
/// In the case of ReadableByteStreamController, a special reader ReadableStreamBYOBReader may be used, which allows users to provide their own
/// buffer to fill bytes into when reading. Otherwise, ReadableStreamDefaultReader is used by default, and this may also be used with byte streams.
///
/// A ReadableStream can be 'tee'd', which splits it into two readable streams which both read the same underlying data, potentially at different
/// paces. This is an area of substantial complexity for the implementation, particularly in the case of byte streams as the alternative reader types
/// must be handled correctly.
///
/// # WritableStream
/// WritableStream knows how to 'push' objects into an underlying sink, generally a user-defined function. It has no special casing for bytes, and so
/// only has one type of controller, WritableStreamDefaultController, and only one type of writer WritableStreamDefaultWriter. The controller is only needed for
/// error handling because writes are signalled via a function call to a user-defined 'write' method which receives the chunk directly.
///
/// Data is written to the stream using a WritableStreamDefaultWriter, which is obtained using stream.getWriter(). A writer 'locks' the stream for writing,
/// preventing other writers from being created. When a writer is released with `writer.releaseLock()`, the stream goes back to having no writer and a new one can be created.
#[derive(rquickjs::JsLifetime)]
struct Constructors<'js>(Object<'js>);

const STREAM_CONSTRUCTORS: &[&str] = &[
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "ReadableByteStreamController",
    "ReadableStream",
    "ReadableStreamBYOBReader",
    "ReadableStreamBYOBRequest",
    "ReadableStreamDefaultController",
    "ReadableStreamDefaultReader",
    "WritableStream",
    "WritableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "TransformStream",
    "TransformStreamDefaultController",
    "TextEncoderStream",
    "TextDecoderStream",
    "CompressionStream",
    "DecompressionStream",
];

pub struct StreamWebModule;

// https://nodejs.org/api/webstreams.html
impl ModuleDef for StreamWebModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare(stringify!(ReadableStream))?;
        declare.declare(stringify!(ReadableStreamDefaultReader))?;
        declare.declare(stringify!(ReadableStreamBYOBReader))?;
        declare.declare(stringify!(ReadableStreamDefaultController))?;
        declare.declare(stringify!(ReadableByteStreamController))?;
        declare.declare(stringify!(ReadableStreamBYOBRequest))?;

        declare.declare(stringify!(WritableStream))?;
        declare.declare(stringify!(WritableStreamDefaultWriter))?;
        declare.declare(stringify!(WritableStreamDefaultController))?;

        declare.declare(stringify!(TransformStream))?;
        declare.declare(stringify!(TransformStreamDefaultController))?;

        declare.declare(stringify!(ByteLengthQueuingStrategy))?;
        declare.declare(stringify!(CountQueuingStrategy))?;

        declare.declare("TextEncoderStream")?;
        declare.declare("TextDecoderStream")?;
        declare.declare("CompressionStream")?;
        declare.declare("DecompressionStream")?;

        declare.declare("default")?;
        Ok(())
    }

    #[inline]
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            // A second Class::define would return different constructors.
            // Capture the originals at startup, even if a global is reassigned.
            let constructors = ctx.userdata::<Constructors>().ok_or_else(|| {
                rquickjs::Exception::throw_message(ctx, "Web Streams not initialized")
            })?;
            for &name in STREAM_CONSTRUCTORS {
                default.set(name, constructors.0.get::<_, Object>(name)?)?;
            }
            Ok(())
        })?;

        Ok(())
    }
}

impl From<StreamWebModule> for ModuleInfo<StreamWebModule> {
    fn from(val: StreamWebModule) -> Self {
        ModuleInfo {
            name: "stream/web",
            module: val,
        }
    }
}

fn stream_disturbed<'js>(
    stream: rquickjs::prelude::This<Class<'js, ReadableStream<'js>>>,
) -> Result<bool> {
    Ok(stream.try_borrow()?.disturbed)
}

pub fn init(ctx: &Ctx) -> Result<()> {
    let globals = &ctx.globals();

    BasePrimordials::init(ctx)?;
    PromisePrimordials::init(ctx)?;
    QueuingStrategyPrimordials::init(ctx)?;
    ArrayConstructorPrimordials::init(ctx)?;
    WritableStreamDefaultControllerPrimordials::init(ctx)?;
    IteratorPrimordials::init(ctx)?;

    // https://min-common-api.proposal.wintertc.org/#api-index
    Class::<ByteLengthQueuingStrategy>::define(globals)?;
    Class::<CountQueuingStrategy>::define(globals)?;

    Class::<ReadableByteStreamController>::define(globals)?;
    Class::<ReadableStream>::define(globals)?;
    Class::<ReadableStreamBYOBReader>::define(globals)?;
    Class::<ReadableStreamBYOBRequest>::define(globals)?;
    Class::<ReadableStreamDefaultController>::define(globals)?;
    Class::<ReadableStreamDefaultReader>::define(globals)?;

    Class::<WritableStream>::define(globals)?;
    Class::<WritableStreamDefaultController>::define(globals)?;

    // This is exposed globally by Node even though its not in the min-common-api
    Class::<WritableStreamDefaultWriter>::define(globals)?;

    Class::<TransformStream>::define(globals)?;
    Class::<TransformStreamDefaultController>::define(globals)?;

    encoding::install_encoding_streams(ctx)?;
    compression::install_compression_streams(ctx)?;

    let constructors = Object::new(ctx.clone())?;
    for &name in STREAM_CONSTRUCTORS {
        let ctor: Object = globals.get(name)?;
        constructors.set(name, ctor.clone())?;
        let proto: Object = ctor.get(PredefinedAtom::Prototype)?;
        lexe_utils::class::enumerable_members(&proto)?;
        if name == "ReadableStream" {
            ctor.prop("from", lexe_utils::class::Enumerable)?;
            let disturbed = rquickjs::Symbol::new_global(ctx.clone(), "nodejs.stream.disturbed")?;
            proto.prop(
                disturbed,
                rquickjs::object::Accessor::new_get(stream_disturbed).configurable(),
            )?;
        }
        if !proto.contains_key(PredefinedAtom::SymbolToStringTag)? {
            proto.prop(
                PredefinedAtom::SymbolToStringTag,
                Property::from(name).configurable(),
            )?;
        }
    }
    transfer::init(ctx, &constructors)?;
    let _ = ctx.store_userdata(Constructors(constructors));
    Ok(())
}
