// SPDX-License-Identifier: Apache-2.0
function collatorOptions(locale, opts, usage) {
  const co = unicodeOption(opts, "collation");
  const kn = booleanOption(opts, "numeric");
  const kf = option(opts, "caseFirst", caseFirstValues);
  const collations =
    usage === "search" ? [] : preference(locale.base, 1).split(",");
  const collation = relevant(locale, "co", co, collations, "default");
  const numeric =
    relevant(
      locale,
      "kn",
      kn === undefined ? undefined : String(kn),
      ["true", "false"],
      "false"
    ) === "true";
  const caseFirst = relevant(locale, "kf", kf, caseFirstValues, "false");
  const sensitivity = option(
    opts,
    "sensitivity",
    ["base", "accent", "case", "variant"],
    "variant"
  );
  const ignorePunctuation = booleanOption(
    opts,
    "ignorePunctuation",
    /^th(-|$)/.test(locale.base)
  );
  const resolved = {
    locale: localeName(locale),
    usage,
    sensitivity,
    ignorePunctuation,
    collation,
    numeric,
    caseFirst,
  };
  const identifier =
    locale.base +
    (usage === "search"
      ? /^de(-|$)/.test(locale.base)
        ? "-u-co-phonebk"
        : "-u-co-search"
      : collation === "default"
        ? ""
        : "-u-co-" + collation);
  return { resolved, identifier };
}
service(
  "Collator",
  collatorOptions,
  {
    compare(data, left, right) {
      data.collator ??= new native.Collator(data.identifier, data.resolved);
      return data.collator.compare(string(left), string(right));
    },
  },
  "compare"
);

const listTypes = ["conjunction", "disjunction", "unit"];
function listParts(locale, style, type, items, asParts) {
  if (!items.length) return [];
  const patterns = localized("lists", locale)[
    3 * indexOf(listTypes, type) + indexOf(widthStyles, style)
  ];
  const output = [];
  const literal = (value) => {
    if (value) add(output, { type: "literal", value });
  };
  const element = (value) => {
    if (asParts) {
      for (const part of value) add(output, part);
    } else add(output, { type: "element", value });
  };
  // A list is folded from the right. CLDR patterns preserve argument
  // order, so stream the leading literals and postpone trailing ones.
  const suffix = [];
  for (let i = 0; i < items.length - 1; i++) {
    const which =
      items.length === 2 ? 0 : i === 0 ? 1 : i === items.length - 2 ? 3 : 2;
    let [left, middle, right] = patterns[which].split(/\{[01]\}/);
    if (!asParts && /^es(-|$)/.test(locale) && i === items.length - 2) {
      if (middle === " y " && /^h?i(?![ae])/i.test(items[i + 1]))
        middle = " e ";
      if (middle === " o " && /^(?:h?o|8|11\b)/i.test(items[i + 1]))
        middle = " u ";
    }
    literal(left);
    element(items[i]);
    literal(middle);
    if (right) add(suffix, right);
  }
  element(items[items.length - 1]);
  while (suffix.length) literal(suffix.pop());
  return output;
}
function formatList({ resolved }, iterable) {
  const list = [];
  if (iterable !== undefined) {
    for (const value of iterable) {
      if (typeof value !== "string")
        throw new TypeError("List items must be strings");
      add(list, value);
    }
  }
  return listParts(resolved.locale, resolved.style, resolved.type, list, false);
}
service(
  "ListFormat",
  (locale, opts) => {
    const type = option(opts, "type", listTypes, "conjunction");
    const style = option(opts, "style", widthStyles, "long");
    return { resolved: { locale: locale.base, type, style } };
  },
  {
    format(data, list) {
      return partString(formatList(data, list));
    },
    formatToParts: formatList,
  }
);

const segmentsProto = {};
const segmentIteratorProto = create(
  getPrototypeOf(getPrototypeOf([][Symbol.iterator]()))
);
tag(segmentIteratorProto, "Segmenter String Iterator");
function segmentAt(data, index) {
  const entry = data.items[index];
  const start = entry >>> 1;
  const end =
    index + 1 < data.items.length
      ? data.items[index + 1] >>> 1
      : data.input.length;
  const result = {
    segment: data.input.slice(start, end),
    index: start,
    input: data.input,
  };
  if (data.words) result.isWordLike = !!(entry & 1);
  return result;
}
method(
  segmentsProto,
  "containing",
  {
    containing(value) {
      const data = state(this, "Segments");
      const index = Math.trunc(+value) || 0;
      if (index < 0 || index >= data.input.length) return undefined;
      let lo = 0,
        hi = data.items.length;
      while (hi - lo > 1) {
        const mid = (lo + hi) >>> 1;
        if (data.items[mid] >>> 1 > index) hi = mid;
        else lo = mid;
      }
      return segmentAt(data, lo);
    },
  }.containing
);
define(segmentsProto, Symbol.iterator, {
  writable: true,
  configurable: true,
  value: {
    [Symbol.iterator]() {
      const data = state(this, "Segments"),
        iter = create(segmentIteratorProto);
      slots.set(iter, { name: "SegmentIterator", data, index: 0 });
      return iter;
    },
  }[Symbol.iterator],
});
method(
  segmentIteratorProto,
  "next",
  {
    next() {
      const iter = state(this, "SegmentIterator");
      if (iter.index === iter.data.items.length)
        return { value: undefined, done: true };
      return { value: segmentAt(iter.data, iter.index++), done: false };
    },
  }.next
);
service(
  "Segmenter",
  (locale, opts) => {
    const granularity = option(
      opts,
      "granularity",
      ["grapheme", "word", "sentence"],
      "grapheme"
    );
    return { resolved: { locale: locale.base, granularity } };
  },
  {
    segment(data, value) {
      const input = string(value);
      // The Rust segmenter uses scalar values. Keep original UTF-16 slices,
      // including lone surrogates, for the result returned to JS.
      data.native ??= new native.Segmenter(data.resolved.locale, data.resolved);
      const items = data.native.boundaries(input.toWellFormed());
      const segments = create(segmentsProto);
      slots.set(segments, {
        name: "Segments",
        input,
        items,
        words: data.resolved.granularity === "word",
      });
      return segments;
    },
  }
);
