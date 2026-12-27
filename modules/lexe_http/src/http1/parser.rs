// SPDX-License-Identifier: Apache-2.0
//! llhttp walks the bytes synchronously. Collect the result first so stream
//! listeners can close, detach, or reenter a socket without invalidating a
//! parser callback. Body ranges stay relative to the caller's current buffer.
use rquickjs::{function::Opt, Array, Class, Ctx, Exception, Object, Result, TypedArray};
use std::{
    ffi::{c_char, c_int, c_void, CStr},
    mem,
    ptr::{self, NonNull},
};

#[repr(C)]
struct ParseResult {
    code: *const c_char,
    reason: *const c_char,
    offset: usize,
}

#[repr(C)]
struct Callbacks {
    begin: extern "C" fn(&mut State),
    fragment: unsafe extern "C" fn(&mut State, c_int, *const u8, usize),
    headers: unsafe extern "C" fn(&mut State, *const c_char, c_int, c_int, c_int, c_int, c_int),
    data: extern "C" fn(&mut State, usize, usize),
    complete: extern "C" fn(&mut State),
}

static CALLBACKS: Callbacks = Callbacks {
    begin: lexe_http_begin,
    fragment: lexe_http_fragment,
    headers: lexe_http_headers,
    data: lexe_http_data,
    complete: lexe_http_complete,
};

extern "C" {
    fn lexe_http_alloc(callbacks: *const Callbacks) -> *mut c_void;
    fn lexe_http_free(reader: *mut c_void);
    fn lexe_http_reset(
        reader: *mut c_void,
        request: c_int,
        head: c_int,
        connect: c_int,
        lenient: c_int,
        max_header: usize,
    );
    fn lexe_http_parse(
        reader: *mut c_void,
        state: *mut c_void,
        data: *const u8,
        size: usize,
    ) -> ParseResult;
}

#[derive(Default)]
struct State {
    target: Vec<u8>,
    field: Vec<u8>,
    value: Vec<u8>,
    fields: Vec<String>,
    events: Vec<Event>,
}
enum Event {
    Begin,
    Headers {
        method: Option<String>,
        status: i32,
        major: i32,
        minor: i32,
        keep_alive: bool,
        upgrade: bool,
        target: String,
        fields: Vec<String>,
    },
    Body(usize, usize),
    End(Vec<String>),
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

// SAFETY: parser.c only invokes these callbacks inside lexe_http_parse with
// the exclusive State pointer passed by execute(). It retains no State or input
// references between calls. Every C string is a constant from llhttp.
extern "C" fn lexe_http_begin(state: &mut State) {
    state.events.push(Event::Begin);
}

unsafe extern "C" fn lexe_http_fragment(state: &mut State, kind: i32, ptr: *const u8, len: usize) {
    let data = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    match kind {
        0 => state.target.extend_from_slice(data),
        1 => state.field.extend_from_slice(data),
        2 => state.value.extend_from_slice(data),
        _ => {
            state.fields.push(latin1(&state.field));
            state
                .fields
                .push(latin1(&state.value).trim_matches([' ', '\t']).to_owned());
            state.field.clear();
            state.value.clear();
        },
    }
}

unsafe extern "C" fn lexe_http_headers(
    state: &mut State,
    method: *const c_char,
    status: i32,
    major: i32,
    minor: i32,
    keep_alive: i32,
    upgrade: i32,
) {
    let method = (!method.is_null()).then(|| {
        unsafe { CStr::from_ptr(method) }
            .to_string_lossy()
            .into_owned()
    });
    state.events.push(Event::Headers {
        method,
        status,
        major,
        minor,
        keep_alive: keep_alive != 0,
        upgrade: upgrade != 0,
        target: latin1(&state.target),
        fields: mem::take(&mut state.fields),
    });
    state.target.clear();
}

extern "C" fn lexe_http_data(state: &mut State, start: usize, len: usize) {
    state.events.push(Event::Body(start, len));
}

extern "C" fn lexe_http_complete(state: &mut State) {
    state.events.push(Event::End(mem::take(&mut state.fields)));
}

#[rquickjs::class(rename = "HTTPParser")]
pub(super) struct Parser {
    reader: NonNull<c_void>,
    state: State,
    stopped: bool,
}
unsafe impl<'js> rquickjs::JsLifetime<'js> for Parser {
    type Changed<'to> = Self;
}
impl<'js> rquickjs::class::Trace<'js> for Parser {
    fn trace<'a>(&self, _: rquickjs::class::Tracer<'a, 'js>) {}
}

impl Drop for Parser {
    fn drop(&mut self) {
        unsafe { lexe_http_free(self.reader.as_ptr()) }
    }
}

pub(super) fn allocate(ctx: Ctx<'_>) -> Result<Class<'_, Parser>> {
    let reader = NonNull::new(unsafe { lexe_http_alloc(&CALLBACKS) })
        .ok_or_else(|| Exception::throw_message(&ctx, "HTTP parser allocation failed"))?;
    Class::instance(
        ctx,
        Parser {
            reader,
            state: State::default(),
            stopped: true,
        },
    )
}

#[rquickjs::methods]
impl Parser {
    fn reset(
        &mut self,
        request: bool,
        head: bool,
        connect: bool,
        lenient: bool,
        max_header: usize,
    ) {
        unsafe {
            lexe_http_reset(
                self.reader.as_ptr(),
                request.into(),
                head.into(),
                connect.into(),
                lenient.into(),
                max_header,
            )
        };
        self.state = State::default();
        self.stopped = false;
    }

    fn execute<'js>(
        &mut self,
        ctx: Ctx<'js>,
        chunk: Opt<TypedArray<'js, u8>>,
    ) -> Result<Array<'js>> {
        if self.stopped {
            return Err(Exception::throw_type(&ctx, "HTTP parser is closed"));
        }
        let (ptr, len) = if let Some(ref bytes) = chunk.0 {
            let bytes = bytes
                .as_bytes()
                .ok_or_else(|| Exception::throw_type(&ctx, "Detached HTTP input"))?;
            (bytes.as_ptr(), bytes.len())
        } else {
            (ptr::null(), 0)
        };
        let state = ptr::from_mut(&mut self.state).cast::<c_void>();
        let outcome = unsafe { lexe_http_parse(self.reader.as_ptr(), state, ptr, len) };
        self.stopped = ptr.is_null() || !outcome.code.is_null() || outcome.offset < len;
        let events = Array::new(ctx.clone())?;
        let mut index = 0;
        for event in self.state.events.drain(..) {
            match event {
                Event::Begin => events.set(index, true)?,
                Event::Headers {
                    method,
                    status,
                    major,
                    minor,
                    keep_alive,
                    upgrade,
                    target,
                    fields,
                } => {
                    let head = Object::new(ctx.clone())?;
                    if let Some(method) = method {
                        head.set("method", method)?;
                    } else {
                        head.set("status", status)?;
                    }
                    head.set("major", major)?;
                    head.set("minor", minor)?;
                    head.set("target", target)?;
                    head.set("keepAlive", keep_alive)?;
                    head.set("upgrade", upgrade)?;
                    head.set("fields", fields)?;
                    self.stopped |= upgrade;
                    events.set(index, head)?;
                },
                Event::Body(start, size) => {
                    events.set(index, start)?;
                    index += 1;
                    events.set(index, size)?;
                },
                Event::End(trailers) => events.set(index, trailers)?,
            }
            index += 1;
        }
        let obj = events.as_object();
        obj.set("bytesParsed", outcome.offset.min(len))?;
        if !outcome.code.is_null() {
            let code = unsafe { CStr::from_ptr(outcome.code) }.to_string_lossy();
            obj.set("code", code.as_ref())?;
            if !outcome.reason.is_null() {
                let reason = unsafe { CStr::from_ptr(outcome.reason) }.to_string_lossy();
                obj.set("reason", reason.as_ref())?;
            }
        }
        Ok(events)
    }
}
