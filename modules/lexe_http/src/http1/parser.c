// SPDX-License-Identifier: Apache-2.0
// Keep llhttp's generated struct and callback ABI on the C side. No JS can
// run while llhttp is walking a borrowed Uint8Array.
#include "llhttp.h"
#include <stdlib.h>
#include <string.h>

// The parser belongs to its allocating Rust module. Keep its callbacks
// with that instance, including when the binary links multiple crate copies.
typedef struct {
  void (*begin)(void*);
  void (*fragment)(void*, int, const char*, size_t);
  void (*headers)(void*, const char*, int, int, int, int, int);
  void (*data)(void*, size_t, size_t);
  void (*complete)(void*);
} callbacks;

typedef struct {
  llhttp_t parser;
  const callbacks* sink;
  size_t max_header;
  size_t header_bytes;
  size_t extension_bytes;
  int head;
  int connect;
  void* output;
  const char* base;
  const char* overflow;
} reader;

typedef struct {
  const char* code;
  const char* reason;
  size_t offset;
} parse_result;

static int begin(llhttp_t* p) {
  reader* r = p->data;
  r->header_bytes = r->extension_bytes = 0;
  r->sink->begin(r->output);
  return 0;
}

static int fragment(llhttp_t* p, int kind, const char* at, size_t n) {
  reader* r = p->data;
  if (n >= r->max_header - r->header_bytes) {
    r->overflow = "HPE_HEADER_OVERFLOW";
    llhttp_set_error_reason(p, "Header overflow");
    return HPE_USER;
  }
  r->header_bytes += n;
  r->sink->fragment(r->output, kind, at, n);
  return 0;
}

static int target(llhttp_t* p, const char* at, size_t n) { return fragment(p, 0, at, n); }
static int field(llhttp_t* p, const char* at, size_t n) { return fragment(p, 1, at, n); }
static int value(llhttp_t* p, const char* at, size_t n) { return fragment(p, 2, at, n); }
static int field_done(llhttp_t* p) {
  reader* r = p->data;
  r->sink->fragment(r->output, 3, "", 0);
  return 0;
}

static int headers(llhttp_t* p) {
  reader* r = p->data;
  const int request = p->type == HTTP_REQUEST;
  const int upgrade = p->upgrade || (r->connect && p->status_code >= 200 && p->status_code < 300);
  r->header_bytes = 0;
  r->sink->headers(r->output, request ? llhttp_method_name(p->method) : NULL,
                   p->status_code, p->http_major, p->http_minor,
                   llhttp_should_keep_alive(p), upgrade);
  return upgrade ? 2 : r->head;
}

static int body(llhttp_t* p, const char* at, size_t n) {
  reader* r = p->data;
  if (n != 0) r->sink->data(r->output, (size_t)(at - r->base), n);
  return 0;
}

static int extension(llhttp_t* p, const char* at, size_t n) {
  reader* r = p->data;
  if (n > 16384 - r->extension_bytes) {
    r->overflow = "HPE_CHUNK_EXTENSIONS_OVERFLOW";
    llhttp_set_error_reason(p, "Chunk extensions overflow");
    return HPE_USER;
  }
  r->extension_bytes += n;
  return 0;
}

static int chunk(llhttp_t* p) {
  ((reader*)p->data)->extension_bytes = 0;
  return 0;
}

static int complete(llhttp_t* p) {
  reader* r = p->data;
  r->sink->complete(r->output);
  return 0;
}

static const llhttp_settings_t settings = {
  .on_message_begin = begin,
  .on_url = target,
  .on_status = target,
  .on_header_field = field,
  .on_header_value = value,
  .on_header_value_complete = field_done,
  .on_headers_complete = headers,
  .on_body = body,
  .on_message_complete = complete,
  .on_chunk_extension_name = extension,
  .on_chunk_extension_value = extension,
  .on_chunk_header = chunk,
};

reader* lexe_http_alloc(const callbacks* sink) {
  reader* r = calloc(1, sizeof(reader));
  if (r) r->sink = sink;
  return r;
}
void lexe_http_free(reader* r) { free(r); }

void lexe_http_reset(reader* r, int request, int head, int connect, int lenient, size_t max_header) {
  llhttp_t* p = &r->parser;
  llhttp_init(p, request ? HTTP_REQUEST : HTTP_RESPONSE, &settings);
  p->data = r;
  r->head = head;
  r->connect = connect;
  r->max_header = max_header;
  r->overflow = NULL;
  if (lenient) {
    llhttp_set_lenient_headers(p, 1);
    llhttp_set_lenient_chunked_length(p, 1);
    llhttp_set_lenient_keep_alive(p, 1);
    llhttp_set_lenient_transfer_encoding(p, 1);
    llhttp_set_lenient_version(p, 1);
    llhttp_set_lenient_data_after_close(p, 1);
    llhttp_set_lenient_optional_lf_after_cr(p, 1);
    llhttp_set_lenient_optional_crlf_after_chunk(p, 1);
    llhttp_set_lenient_optional_cr_before_lf(p, 1);
    llhttp_set_lenient_spaces_after_chunk_size(p, 1);
  }
}

parse_result lexe_http_parse(reader* r, void* output, const char* data, size_t n) {
  llhttp_t* p = &r->parser;
  r->output = output;
  r->base = data;
  llhttp_errno_t err = data ? llhttp_execute(p, data, n) : llhttp_finish(p);
  r->base = NULL;
  r->output = NULL;
  parse_result result = { NULL, NULL, n };
  if (err != HPE_OK) {
    const char* pos = llhttp_get_error_pos(p);
    if (pos && data) result.offset = (size_t)(pos - data);
    if (err != HPE_PAUSED_UPGRADE) {
      result.code = r->overflow ? r->overflow : llhttp_errno_name(err);
      result.reason = llhttp_get_error_reason(p);
    }
  }
  return result;
}
