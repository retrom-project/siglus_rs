"""Connect wasm-bindgen's pinned generated ABI to JS promise integration.

Downloads, ranges, cache and cancellation remain in the embedding's Content I/O.
"""
import re


def once(source, old, new):
    if source.count(old) != 1:
        raise ValueError("SIGLUS_JSPI_GLUE_MISMATCH: " + old)
    return source.replace(old, new)


def enable_jspi(source, *, require_framebuffer=False):
    for name in ["siglusReadFileRange", "siglusRenameFile"]:
        pattern = (r"(__wbg_" + name + r"_[a-z0-9]+): function\(\) \{ return handleError\(function \(([^)]*)\) \{\n"
                   r"            (?:const ret = )?" + name + r"\(([^\n]*)\);\n"
                   r"(?:            return ret;\n)?        \}, arguments\); \},")
        replacement = (r"\1: new WebAssembly.Suspending(function() { return handleError(function (\2) {\n"
                       r"            const ret = " + name + r"(\3);\n"
                       r"            return ret && typeof ret.then === 'function' ? ret.catch(error => handleError(() => {throw error;}, [])) : ret;\n"
                       r"        }, arguments); }),")
        source, count = re.subn(pattern, replacement, source)
        if count < 1 or source.count(name + "(") != count:
            raise ValueError("SIGLUS_JSPI_IMPORT_MISMATCH: " + name)
    # Hover and key processing can load resources too. Every mutable host entry
    # must be a promise root, not just the frame loop and checkpoint writer.
    class_entries = [
        ("RetromGame", True, [
            ("static create(prepared)", "retromgame_create"),
            ("step(dt_ms)", "retromgame_step"),
            ("persist()", "retromgame_persist"),
            ("pointer(x, y, button, down)", "retromgame_pointer"),
            ("key(code, down)", "retromgame_key"),
            ("wheel(delta)", "retromgame_wheel"),
            ("text(text)", "retromgame_text"),
            ("volume(volume)", "retromgame_volume"),
            ("paused(paused)", "retromgame_paused"),
            ("stop()", "retromgame_stop"),
        ]),
        ("RetromFramebufferGame", require_framebuffer, [
            ("static create(engine, nls)", "retromframebuffergame_create"),
            ("step(dt_ms)", "retromframebuffergame_step"),
            ("persist()", "retromframebuffergame_persist"),
            ("pointer(x, y, button, down)", "retromframebuffergame_pointer"),
            ("key(code, down)", "retromframebuffergame_key"),
            ("wheel(delta)", "retromframebuffergame_wheel"),
            ("text(text)", "retromframebuffergame_text"),
            ("volume(volume)", "retromframebuffergame_volume"),
            ("paused(paused)", "retromframebuffergame_paused"),
            ("stop()", "retromframebuffergame_stop"),
        ]),
    ]
    top_entries = [
        ("export function siglus_wasm_vfs_read_len(path)", "siglus_wasm_vfs_read_len"),
    ]
    exports = []
    for class_name, required, entries in class_entries:
        host = re.search(r"export class " + class_name + r" \{[\s\S]*?\n\}", source)
        if host is None:
            if required:
                raise ValueError("SIGLUS_JSPI_GLUE_MISMATCH: " + class_name)
            continue
        original_host = host.group()
        converted_host = original_host
        for signature, export in entries:
            replacement = signature.replace("static ", "static async ") if signature.startswith("static ") else "async " + signature
            converted_host = once(converted_host, signature + " {", replacement + " {")
            converted_host = once(converted_host, "wasm." + export + "(", "await wasm." + export + "(")
            exports.append(export)
        source = once(source, original_host, converted_host)
    for signature, export in top_entries:
        replacement = signature.replace("export function ", "export async function ")
        source = once(source, signature + " {", replacement + " {")
        source = once(source, "wasm." + export + "(", "await wasm." + export + "(")
        exports.append(export)
    wrapped = ", ".join(name + ": WebAssembly.promising(instance.exports." + name + ")" for name in exports)
    source = once(source, "    wasm = instance.exports;", "    wasm = {...instance.exports, " + wrapped + "};")
    source = once(source, "function __wbg_get_imports() {", "function __wbg_get_imports() {\n"
                  "    if (typeof WebAssembly.Suspending !== 'function' || typeof WebAssembly.promising !== 'function') "
                  "throw new Error('SIGLUS_BROWSER_ASYNC_WASM_UNAVAILABLE');")
    return source
