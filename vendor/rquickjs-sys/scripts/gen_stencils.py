#!/usr/bin/env python3
"""
Compile qjs_jit_stencils.c with Clang 21 (preserve_none + musttail)
and extract machine code + relocations into qjs_stencils_x86_64.h.
Zero external Python dependencies (uses stdlib struct/subprocess only).
"""
import os
import struct
import subprocess
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
QJS_DIR = os.path.normpath(os.path.join(SCRIPT_DIR, "..", "quickjs"))
SRC_C = os.path.join(QJS_DIR, "qjs_jit_stencils.c")
OBJ_O = os.path.join(QJS_DIR, "qjs_jit_stencils.o")
OUT_H = os.path.join(QJS_DIR, "qjs_stencils_x86_64.h")

SYM_TO_KIND = {
    "_QJS_NEXT":     "QJS_PATCH_NEXT",
    "_QJS_TARGET":   "QJS_PATCH_TARGET",
    "_QJS_IMM32_0":  "QJS_PATCH_IMM32_0",
    "_QJS_IMM32_1":  "QJS_PATCH_IMM32_1",
    "_QJS_IMM64_0":  "QJS_PATCH_IMM64_0",
    "_QJS_IMM64_1":  "QJS_PATCH_IMM64_1",
    "_QJS_HELPER_0": "QJS_PATCH_HELPER_0",
    "_QJS_HELPER_1": "QJS_PATCH_HELPER_1",
}

# ELF64 x86_64 relocation types
R_X86_64_64    = 1
R_X86_64_PC32  = 2
R_X86_64_PLT32 = 4
R_X86_64_32    = 10
R_X86_64_32S   = 11

RELOC_MAP = {
    R_X86_64_64:    "QJS_RELOC_ABS64",
    R_X86_64_PC32:  "QJS_RELOC_PC32",
    R_X86_64_PLT32: "QJS_RELOC_PC32",
    R_X86_64_32:    "QJS_RELOC_ABS32",
    R_X86_64_32S:   "QJS_RELOC_ABS32",
}


def read_cstr(buf, off):
    end = buf.index(b"\x00", off)
    return buf[off:end].decode("ascii")


def parse_elf64(data):
    e_shoff = struct.unpack_from("<Q", data, 40)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 58)

    sections = []
    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        sh_name, sh_type, sh_flags, sh_addr, sh_offset, sh_size, sh_link, sh_info, sh_addralign, sh_entsize = (
            struct.unpack_from("<IIQQQQIIQQ", data, off)
        )
        sections.append({
            "idx": i, "name_off": sh_name, "type": sh_type, "flags": sh_flags,
            "offset": sh_offset, "size": sh_size, "link": sh_link, "info": sh_info,
            "entsize": sh_entsize,
        })

    shstr = data[sections[e_shstrndx]["offset"] : sections[e_shstrndx]["offset"] + sections[e_shstrndx]["size"]]
    for s in sections:
        s["name"] = read_cstr(shstr, s["name_off"])

    # Symbol table
    symtab = next(s for s in sections if s["type"] == 2)  # SHT_SYMTAB
    strtab = sections[symtab["link"]]
    str_data = data[strtab["offset"] : strtab["offset"] + strtab["size"]]

    symbols = []
    n_syms = symtab["size"] // symtab["entsize"]
    for i in range(n_syms):
        off = symtab["offset"] + i * symtab["entsize"]
        st_name, st_info, st_other, st_shndx, st_value, st_size = struct.unpack_from("<IBBHQQ", data, off)
        symbols.append({
            "name": read_cstr(str_data, st_name),
            "shndx": st_shndx,
            "value": st_value,
            "size": st_size,
        })

    # Collect .text.* stencils and their .rela.text.* relocations
    rela_by_target = {}
    for s in sections:
        if s["type"] == 4:  # SHT_RELA
            relas = []
            n = s["size"] // s["entsize"]
            for i in range(n):
                off = s["offset"] + i * s["entsize"]
                r_offset, r_info, r_addend = struct.unpack_from("<QQq", data, off)
                r_sym = r_info >> 32
                r_type = r_info & 0xffffffff
                relas.append((r_offset, r_type, r_addend, symbols[r_sym]["name"]))
            rela_by_target[s["info"]] = relas

    stencils = []
    for s in sections:
        if s["name"].startswith(".text.stencil_") or s["name"] == ".text.qjs_jit_trampoline":
            fn_name = s["name"][len(".text."):]
            code = data[s["offset"] : s["offset"] + s["size"]]
            relas = rela_by_target.get(s["idx"], [])
            patches = []
            for r_off, r_type, r_add, sym_name in relas:
                if sym_name not in SYM_TO_KIND:
                    raise RuntimeError(f"Unexpected relocation symbol '{sym_name}' in {fn_name} (type={r_type})")
                if r_type not in RELOC_MAP:
                    raise RuntimeError(f"Unsupported relocation type {r_type} for {sym_name} in {fn_name}")
                patches.append((r_off, SYM_TO_KIND[sym_name], RELOC_MAP[r_type], r_add))

            # Detect trailing 5-byte `jmp rel32` to _QJS_NEXT so sequential stencils can fall through
            fallthrough_size = len(code)
            if len(code) >= 5 and code[-5] == 0xE9:
                for p in patches:
                    if p[0] == len(code) - 4 and p[1] == "QJS_PATCH_NEXT" and p[2] == "QJS_RELOC_PC32":
                        fallthrough_size = len(code) - 5
                        break

            stencils.append((fn_name, code, fallthrough_size, patches))

    return stencils


def main():
    clang = os.environ.get("CLANG", "clang")
    cmd = [
        clang, "-O3", "-fno-pic", "-fno-pie", "-fno-stack-protector",
        "-fomit-frame-pointer", "-ffunction-sections", "-fno-asynchronous-unwind-tables",
        "-fno-jump-tables", "-mno-red-zone",
        "-c", SRC_C, "-o", OBJ_O,
    ]
    print("Running:", " ".join(cmd))
    subprocess.run(cmd, check=True)

    with open(OBJ_O, "rb") as f:
        data = f.read()
    os.remove(OBJ_O)

    stencils = parse_elf64(data)
    total_bytes = sum(len(c) for _, c, _, _ in stencils)
    print(f"Extracted {len(stencils)} stencils, total machine code: {total_bytes} bytes ({total_bytes / 1024:.2f} KiB)")

    lines = [
        "/* Auto-generated by scripts/gen_stencils.py — DO NOT EDIT MANUALLY */",
        "#ifndef QJS_STENCILS_X86_64_H",
        "#define QJS_STENCILS_X86_64_H",
        '#include "qjs_jit_abi.h"',
        "",
    ]

    for fn_name, code, ft_size, patches in stencils:
        hex_bytes = ", ".join(f"0x{b:02x}" for b in code)
        lines.append(f"static const uint8_t {fn_name}_code[{len(code)}] = {{ {hex_bytes} }};")
        if patches:
            p_items = ", ".join(f"{{ {off}, {kind}, {rtype}, {add} }}" for off, kind, rtype, add in patches)
            lines.append(f"static const QjsStencilPatch {fn_name}_patches[{len(patches)}] = {{ {p_items} }};")
            lines.append(
                f"static const QjsStencilDesc desc_{fn_name} = {{ {fn_name}_code, {len(code)}, {ft_size}, {fn_name}_patches, {len(patches)} }};"
            )
        else:
            lines.append(
                f"static const QjsStencilDesc desc_{fn_name} = {{ {fn_name}_code, {len(code)}, {ft_size}, NULL, 0 }};"
            )
        lines.append("")

    lines.append("#endif /* QJS_STENCILS_X86_64_H */")

    with open(OUT_H, "w") as f:
        f.write("\n".join(lines) + "\n")
    print(f"Wrote {OUT_H}")


if __name__ == "__main__":
    main()
