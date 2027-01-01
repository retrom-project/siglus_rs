import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import {test} from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("./bridge.mjs", import.meta.url), "utf8");

async function fixture(failure, hooks = {}, extraEnv = {}) {
  const contexts = [];
  const events = new Map(), docEvents = new Map(), frames = new Map(), calls = [], languageCodes = [];
  const writtenFiles = new Map();
  let nextFrame = 0;
  const target = {
    addEventListener(type, handler) {events.set(type, handler);},
    removeEventListener(type) {events.delete(type);},
  };
  const docTarget = extraEnv.document ?? {
    hidden: false,
    addEventListener(type, handler) {docEvents.set(type, handler);},
    removeEventListener(type) {docEvents.delete(type);},
  };
  class AudioContext {
    state = "running";
    constructor() {contexts.push(this);}
    async suspend() {this.state = "suspended";}
    async resume() {this.state = "running";}
    async close() {this.state = "closed";}
  }
  const memory = {buffer: new ArrayBuffer(20)};
  new Uint8Array(memory.buffer, 4, 16).set([10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]);
  const drawn = [];
  const context = vm.createContext({AudioContext, Set, Blob, Uint8ClampedArray, Uint8Array, DataView, TextEncoder,
    failure, hooks, calls, languageCodes, writtenFiles, memory, drawn, extraEnv,
    window: target,
    document: docTarget,
    ...(extraEnv.fetch ? {fetch: extraEnv.fetch} : {}),
    ...(extraEnv.Worker ? {Worker: extraEnv.Worker} : {}),
    ...(extraEnv.indexedDB ? {indexedDB: extraEnv.indexedDB} : {}),
    ...(extraEnv.crypto ? {crypto: extraEnv.crypto} : {}),
    requestAnimationFrame: callback => {frames.set(++nextFrame, callback); return nextFrame;},
    cancelAnimationFrame: id => frames.delete(id),
  });
  const modules = new Map();
  const module = (name, code) => {
    const result = new vm.SourceTextModule(code, {context, identifier: name});
    modules.set(name, result); return result;
  };
  // web-sys caches the platform constructor when its generated module is
  // evaluated. Preserve that timing: replacing the global afterwards is late.
  module("./pkg/siglus_scene_vm.js", `
    const CachedAudioContext = AudioContext;
    export default async () => {if (failure === "init") throw Error("init failed"); return {memory};};
    export function retrom_resource_key(game, scene) {
      calls.push("resource_key:main");
      return extraEnv.resourceKeyFn ? extraEnv.resourceKeyFn(game, scene) : "override_string_encryption = \\"mdl\\"\\n";
    }
    export function retrom_clear_default_font() {calls.push("defaultFont:clear");}
    export function retrom_set_default_font(bytes) {
      if (failure === "defaultFont") throw Error("invalid default font bytes");
      calls.push("defaultFont:set:" + bytes.length);
    }
    export function retrom_clear_text_hook() {calls.push("hook:clear");}
    export function retrom_set_text_hook(bytes) {
      if (failure === "textHook") throw Error("invalid RTXTTHK1");
      calls.push("hook:set:" + bytes.length);
    }
    export function retrom_set_language_code(code) {languageCodes.push(code);}
    export function launcherClearFonts() {calls.push("fonts:clear");}
    export function launcherAddFont(bytes) {calls.push("fonts:add:" + bytes.length);}
    export class RetromRenderer {static async create() {return new RetromRenderer();}}
    export class RetromGame {
      static async create() {
        new CachedAudioContext();
        if (failure === "create") throw Error("create failed");
        return new RetromGame();
      }
      width() {return 1280;} height() {return 720;}
      async step() {calls.push("step"); return hooks.step ? await hooks.step() : false;}
      persist() {calls.push("persist");} stop() {calls.push("stop"); hooks.stop?.();}
      free() {calls.push("free");} paused() {calls.push("paused");}
      key(code, down) {calls.push(extraEnv.detailedKeys ? "key:" + code + ":" + down : "key");}
      text() {calls.push("text");} volume() {calls.push("volume");}
      pointer(...args) {calls.push("pointer"); return hooks.pointer?.(...args);}
    }
    export class RetromFramebufferGame {
      static async create(engine, nls) {
        new CachedAudioContext();
        calls.push("fb:create:" + engine + ":" + nls);
        if (failure === "create") throw Error("create failed");
        return new RetromFramebufferGame();
      }
      width() {return 2;} height() {return 2;}
      frame_ptr() {return 4;} frame_len() {return 16;}
      frame_generation() {return hooks.frameGeneration ? hooks.frameGeneration() : undefined;}
      cursor_visible() {return true;}
      has_save_progress() {return hooks.hasProgress ? Boolean(hooks.hasProgress()) : Boolean(hooks.progress);}
      async step(dt) {calls.push("fb:step:" + (dt > 0)); return hooks.step ? await hooks.step() : false;}
      persist() {calls.push("persist");} stop() {calls.push("stop"); hooks.stop?.();}
      free() {calls.push("free");} paused(v) {calls.push("paused:" + v);}
      key(code, down) {calls.push("key:" + code + ":" + down);} text() {calls.push("text");}
      volume(v) {calls.push("volume:" + v);}
      pointer(...args) {calls.push("pointer"); return hooks.pointer?.(...args);}
    }
  `);
  module("./project.mjs", `
    export const projectView = (_files, _lang, _readFile, overlayRoots = []) => {
      calls.push("view:" + JSON.stringify(overlayRoots));
      if (extraEnv.viewFactory) return extraEnv.viewFactory(writtenFiles, _readFile);
      return {
        exists: () => true,
        count: () => 0,
        set: (name, bytes) => writtenFiles.set(name, bytes),
      };
    };
    export const resolveOverlayFont = (files, _roots, fontPath) => {
      const found = files.find(f => f.path === fontPath);
      if (!found) throw new Error("SIGLUS_OVERLAY_FONT_MISSING");
      return found;
    };
  `);
  module("../wasm/siglus_save_store.js", `
    export class SiglusSaveStore {
      constructor(config) {this.config = config;}
      static transient(_scope, _base, _err, config) {return new SiglusSaveStore(config);}
      bind() {} async close() {} list() {return [];}
      async export() {return {format: this.config?.format ?? "siglus-save-files", files: []};}
    }
  `);
  const load = async name => {
    const result = modules.get(name);
    if (!result) throw Error("unexpected import: " + name);
    if (result.status === "unlinked") await result.link(load);
    if (result.status === "linked") await result.evaluate();
    return result;
  };
  const bridge = new vm.SourceTextModule(source, {
    context,
    identifier: "bridge.mjs",
    importModuleDynamically: load,
    initializeImportMeta(meta) {
      if (extraEnv.importMetaUrl) meta.url = extraEnv.importMetaUrl;
    },
  });
  await bridge.link(load); await bridge.evaluate();
  const create = (extra = {}) => bridge.namespace.create({canvas: {
    style: {},
    getContext(kind) {
      if (kind !== "2d") return null;
      return {
        createImageData(w, h) {return {width: w, height: h, data: new Uint8ClampedArray(w * h * 4)};},
        putImageData(img) {drawn.push([...img.data]);},
      };
    },
    focus() {}, getBoundingClientRect() {return {left: 0, top: 0, width: 1280, height: 720};}, ...target,
  }, files: [], language: "chs", identity: "test", onFailure: error => {throw error;}, ...extra});
  return {create, contexts, context, AudioContext, calls, languageCodes, writtenFiles, events, docEvents, docTarget, frames, drawn,
    frame() {const [id, callback] = frames.entries().next().value; frames.delete(id); callback();}};
}

test("pause, resume and close control the context created by cached wasm imports", async () => {
  const f = await fixture();
  const session = await f.create();
  assert.equal(f.contexts.length, 1);
  await session.pause(); assert.equal(f.contexts[0].state, "suspended");
  await session.resume(); assert.equal(f.contexts[0].state, "running");
  await session.close(); assert.equal(f.contexts[0].state, "closed");
  assert.equal(f.context.AudioContext, f.AudioContext);
  await session.close();
});

test("initialization failure restores the browser constructor", async () => {
  const f = await fixture("init");
  await assert.rejects(f.create(), /init failed/);
  assert.equal(f.context.AudioContext, f.AudioContext);
});

test("failed game creation closes audio allocated before the error", async () => {
  const f = await fixture("create");
  await assert.rejects(f.create(), /create failed/);
  assert.equal(f.contexts[0].state, "closed");
  assert.equal(f.context.AudioContext, f.AudioContext);
});

test("input, pause and checkpoint wait for the suspended engine step", async () => {
  const hooks = {}, f = await fixture(undefined, hooks), session = await f.create();
  let finish;
  hooks.step = () => new Promise(resolve => {finish = resolve;});
  f.calls.length = 0;
  f.frame(); await Promise.resolve();
  f.events.get("keydown")({type: "keydown", code: "Enter", key: "Enter", preventDefault() {}});
  const pause = session.pause(), checkpoint = session.export();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(f.calls, ["step"]);
  finish(false); await pause; await checkpoint;
  assert.deepEqual(f.calls.slice(1).sort(), ["key", "paused", "persist"]);
  assert.equal(f.frames.size, 0);
  hooks.step = undefined;
  await session.resume(); assert.equal(f.frames.size, 1);
  await session.close();
});

test("closing a suspended step waits for unwind without rescheduling or reporting an abort", async () => {
  const hooks = {}, f = await fixture(undefined, hooks), session = await f.create();
  let reject;
  hooks.step = () => new Promise((_, failed) => {reject = failed;});
  f.calls.length = 0;
  f.frame(); await Promise.resolve();
  const closing = session.close();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(f.calls, ["step"]);
  assert.equal(f.contexts[0].state, "running");
  reject(new Error("Content I/O cancelled"));
  await closing;
  assert.deepEqual(f.calls, ["step", "persist", "stop", "free"]);
  assert.equal(f.contexts[0].state, "closed");
  assert.equal(f.frames.size, 0);
  assert.equal(f.events.size, 0);
});

test("a pointer callback can suspend for content before checkpoint or shutdown enters Wasm", async () => {
  const hooks = {}, f = await fixture(undefined, hooks), session = await f.create();
  let finish;
  const reading = new Promise(resolve => {finish = resolve;});
  hooks.pointer = () => reading;
  f.calls.length = 0;
  f.events.get("pointerdown")({type: "pointerdown", clientX: 10, clientY: 20, button: 0, preventDefault() {}});
  await new Promise(resolve => setImmediate(resolve));
  const checkpoint = session.export();
  try {
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(f.calls, ["pointer"]);
  } finally {finish(); await checkpoint; await session.close();}
});

test("shutdown still releases Wasm and audio when stopping the engine throws", async () => {
  const hooks = {stop() {throw Error("stop failed");}}, f = await fixture(undefined, hooks), session = await f.create();
  await assert.rejects(session.close(), /stop failed/);
  assert.equal(f.contexts[0].state, "closed");
  assert.ok(f.calls.includes("free"));
  assert.equal(f.context.AudioContext, f.AudioContext);
});

test("framebuffer engines render via 2D canvas, track native save progress safely across JSPI suspension, and forward pause/volume/PageUp", async () => {
  let resumeStep, inStep = false;
  let stepCount = 0;
  const hooks = {
    progress: false,
    step() {
      stepCount++;
      if (stepCount === 2) {
        inStep = true;
        return new Promise(resolve => {resumeStep = () => {inStep = false; resolve(false);};});
      }
    },
    hasProgress() {
      if (inStep) throw new Error("recursive use of an object detected");
      return hooks.progress;
    },
  }, f = await fixture(undefined, hooks);
  const session = await f.create({engine: "avg32", nls: "gbk", language: undefined});
  assert.ok(f.calls.includes("fonts:clear"));
  assert.ok(f.calls.includes("fb:create:avg32:gbk"));
  assert.equal(f.drawn.length, 1);
  assert.deepEqual(f.drawn[0].slice(0, 4), [10, 20, 30, 255]);
  assert.equal(session.status().progress, false);
  // Trigger next rAF step which suspends in JSPI, then poll status() concurrently.
  f.frame();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(inStep, true);
  assert.equal(session.status().progress, false);
  hooks.progress = true;
  resumeStep();
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(session.status().progress, true);
  f.events.get("keydown")({type: "keydown", code: "PageUp", key: "PageUp", preventDefault() {}});
  session.volume(0.5);
  await new Promise(resolve => setImmediate(resolve));
  await session.pause();
  await session.resume();
  const exported = await session.export();
  assert.equal(exported.snapshot.format, "avg32-save-files");
  assert.ok(f.calls.includes("key:33:true"));
  assert.ok(f.calls.includes("volume:0.5"));
  assert.ok(f.calls.includes("paused:true"));
  assert.ok(f.calls.includes("paused:false"));
  await session.close();
});

test("framebuffer bridge forwards overlayRoots and registers overlayFontPath before engine creation", async () => {
  const f = await fixture();
  const session = await f.create({
    engine: "reallive",
    nls: "gbk",
    language: undefined,
    files: [{path: ".retrom/patches/cn/patch.ttf", sizeBytes: 12}],
    overlayRoots: [".retrom/patches/cn"],
    overlayFontPath: ".retrom/patches/cn/patch.ttf",
    readFile: async (_path, _off, len) => new Uint8Array(len).fill(7),
  });
  assert.deepEqual(f.calls.slice(0, 6), [
    "defaultFont:clear",
    "hook:clear",
    'view:[".retrom/patches/cn"]',
    "fonts:clear",
    "fonts:add:12",
    "fb:create:reallive:gbk",
  ]);
  await session.close();
});

test("bridge clears text hook by default and forwards Uint8Array or ArrayBuffer before engine creation", async () => {
  const f = await fixture();
  const s1 = await f.create();
  assert.deepEqual(f.calls.slice(0, 2), ["defaultFont:clear", "hook:clear"]);
  assert.ok(!f.calls.some(c => c.startsWith("hook:set:")));
  await s1.close();

  f.calls.length = 0;
  const s2 = await f.create({textHook: new Uint8Array([1, 2, 3, 4])});
  assert.deepEqual(f.calls.slice(0, 3), ["defaultFont:clear", "hook:clear", "hook:set:4"]);
  await s2.close();

  f.calls.length = 0;
  const ab = new ArrayBuffer(8);
  const s3 = await f.create({engine: "reallive", nls: "auto", language: undefined, textHook: ab});
  assert.deepEqual(f.calls.slice(0, 3), ["defaultFont:clear", "hook:clear", "hook:set:8"]);
  assert.ok(f.calls.indexOf("hook:set:8") < f.calls.indexOf("fb:create:reallive:auto"));
  await s3.close();

  const fBad = await fixture();
  await assert.rejects(fBad.create({textHook: new Uint8Array(0)}), /SIGLUS_TEXT_HOOK_INVALID/);
  await assert.rejects(fBad.create({textHook: "bad"}), /SIGLUS_TEXT_HOOK_INVALID/);
});

test("bridge loads host default font via fontURL or loadFont before creating Siglus, RealLive, or AVG32", async () => {
  const fetched = [];
  const mockFetch = async url => {
    fetched.push(url);
    if (url.includes("missing")) return {ok: false, status: 404, async arrayBuffer() {return new ArrayBuffer(0);}};
    if (url.includes("empty")) return {ok: true, status: 200, async arrayBuffer() {return new ArrayBuffer(0);}};
    return {ok: true, status: 200, async arrayBuffer() {return new Uint8Array([0x4f, 0x54, 0x54, 0x4f, 1, 2]).buffer;}};
  };

  // 1) Siglus via fontURL.
  const f1 = await fixture(undefined, {}, {fetch: mockFetch});
  const s1 = await f1.create({engine: "siglus", language: "original", fontURL: "blob:https://retrom.test/cjk-font.otf"});
  assert.deepEqual(fetched, ["blob:https://retrom.test/cjk-font.otf"]);
  assert.deepEqual(f1.calls.slice(0, 3), ["defaultFont:clear", "defaultFont:set:6", "hook:clear"]);
  await s1.close();

  // 2) RealLive via fontURL + overlayFontPath keeps default font and overlay font distinct.
  const f2 = await fixture(undefined, {}, {fetch: mockFetch});
  const s2 = await f2.create({
    engine: "reallive",
    nls: "gbk",
    language: undefined,
    fontURL: "blob:https://retrom.test/pan-cjk.ttf",
    files: [{path: ".retrom/patches/cn/patch.ttf", sizeBytes: 12}],
    overlayRoots: [".retrom/patches/cn"],
    overlayFontPath: ".retrom/patches/cn/patch.ttf",
    readFile: async (_path, _off, len) => new Uint8Array(len).fill(7),
  });
  assert.deepEqual(f2.calls.slice(0, 7), [
    "defaultFont:clear",
    "defaultFont:set:6",
    "hook:clear",
    'view:[".retrom/patches/cn"]',
    "fonts:clear",
    "fonts:add:12",
    "fb:create:reallive:gbk",
  ]);
  await s2.close();

  // 3) AVG32 via loadFont callback (takes precedence over fontURL and supports ArrayBuffer).
  let loadCalls = 0;
  const f3 = await fixture(undefined, {}, {fetch: mockFetch});
  const s3 = await f3.create({
    engine: "avg32",
    nls: "sjis",
    language: undefined,
    fontURL: "blob:https://retrom.test/unused",
    loadFont: async () => {loadCalls++; return new Uint8Array([0, 1, 0, 0, 9, 8, 7]).buffer;},
  });
  assert.equal(loadCalls, 1);
  assert.ok(!fetched.includes("blob:https://retrom.test/unused"));
  assert.deepEqual(f3.calls.slice(0, 3), ["defaultFont:clear", "defaultFont:set:7", "hook:clear"]);
  assert.ok(f3.calls.indexOf("defaultFont:set:7") < f3.calls.indexOf("fb:create:avg32:sjis"));
  await s3.close();

  // 4) HTTP error, empty payload, and WASM font rejection fail cleanly and restore AudioContext.
  const f404 = await fixture(undefined, {}, {fetch: mockFetch});
  await assert.rejects(f404.create({fontURL: "blob:https://retrom.test/missing"}), /SIGLUS_FONT_LOAD_FAILED/);
  assert.equal(f404.context.AudioContext, f404.AudioContext);

  const fEmpty = await fixture(undefined, {}, {fetch: mockFetch});
  await assert.rejects(fEmpty.create({fontURL: "blob:https://retrom.test/empty"}), /SIGLUS_FONT_LOAD_FAILED/);
  assert.equal(fEmpty.context.AudioContext, fEmpty.AudioContext);

  const fInvalid = await fixture("defaultFont", {}, {fetch: mockFetch});
  await assert.rejects(fInvalid.create({fontURL: "blob:https://retrom.test/corrupt"}), /invalid default font bytes/);
  assert.equal(fInvalid.context.AudioContext, fInvalid.AudioContext);
});

test("framebuffer bridge skips redundant putImageData when frame_generation is unchanged", async () => {
  let gen = 1;
  const f = await fixture(undefined, {frameGeneration: () => gen});
  const session = await f.create({engine: "reallive", nls: "auto", language: undefined});
  assert.equal(f.drawn.length, 1);
  // Step with unchanged generation: skip redundant canvas upload.
  f.frame();
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(f.drawn.length, 1);
  // Step with incremented generation: upload the new frame.
  gen = 2;
  f.frame();
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(f.drawn.length, 2);
  await session.close();
});

test("bridge suppresses repeated keydown, reconciles stuck modifiers, and releases input on visibilitychange", async () => {
  const f = await fixture(undefined, {}, {detailedKeys: true});
  const session = await f.create({engine: "reallive", nls: "auto", language: undefined});
  f.calls.length = 0;

  let prevented = 0;
  const keydown = f.events.get("keydown");
  const pointermove = f.events.get("pointermove");
  keydown({type: "keydown", code: "ControlLeft", key: "Control", ctrlKey: true, repeat: false, preventDefault() {prevented++;}});
  // Auto-repeat while Ctrl is already held must not flood game.key(17, true),
  // while still calling preventDefault().
  keydown({type: "keydown", code: "ControlLeft", key: "Control", ctrlKey: true, repeat: true, preventDefault() {prevented++;}});
  keydown({type: "keydown", code: "ControlLeft", key: "Control", ctrlKey: true, repeat: true, preventDefault() {prevented++;}});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(prevented, 3);
  assert.deepEqual(f.calls, ["key:17:true"]);

  // Pointer event reporting ctrlKey === false reconciles missed Ctrl keyup.
  f.calls.length = 0;
  pointermove({type: "pointermove", clientX: 50, clientY: 60, ctrlKey: false, shiftKey: false, preventDefault() {}});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(f.calls, ["key:17:false", "pointer"]);

  // Shift stuck recovery via keydown reporting shiftKey === false.
  f.calls.length = 0;
  keydown({type: "keydown", code: "ShiftLeft", key: "Shift", shiftKey: true, repeat: false, preventDefault() {}});
  keydown({type: "keydown", code: "Enter", key: "Enter", shiftKey: false, ctrlKey: false, repeat: false, preventDefault() {}});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(f.calls, ["key:16:true", "key:16:false", "key:13:true"]);

  // visibilitychange to hidden releases all currently held keys.
  f.calls.length = 0;
  f.docTarget.hidden = true;
  f.docEvents.get("visibilitychange")();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(f.calls, ["key:13:false"]);

  await session.close();
  assert.equal(f.docEvents.size, 0);
});

test("bridge configures Siglus language code for chs and clears it for original or non-Siglus", async () => {
  const f = await fixture();
  const s1 = await f.create({engine: "siglus", language: "chs"});
  await s1.close();
  const s2 = await f.create({engine: "siglus", language: "original"});
  await s2.close();
  const s3 = await f.create({engine: "reallive", nls: "auto", language: "chs"});
  await s3.close();
  assert.deepEqual(f.languageCodes, ["zh", null, null]);
});

test("bridge offloads encrypted Siglus key recovery to Worker, caches in IndexedDB, and falls back cleanly", async () => {
  const idbStore = new Map();
  const mockIndexedDB = {
    open() {
      const req = {};
      queueMicrotask(() => {
        req.result = {
          objectStoreNames: {contains: () => true},
          createObjectStore() {},
          close() {},
          transaction(_store, mode) {
            const tx = {};
            tx.objectStore = () => ({
              get(key) {
                const r = {};
                queueMicrotask(() => {r.result = idbStore.get(key); r.onsuccess?.();});
                return r;
              },
              put(val, key) {
                idbStore.set(key, val);
                queueMicrotask(() => {tx.oncomplete?.();});
              },
            });
            return tx;
          },
        };
        req.onsuccess?.();
      });
      return req;
    },
  };

  const gameexe = new Uint8Array(32);
  new DataView(gameexe.buffer).setUint32(4, 1, true); // exe key required
  const scenepck = new Uint8Array(128);
  new DataView(scenepck.buffer).setUint32(84, 1, true);

  const viewFactory = writtenFiles => ({
    exists: name => name === "Gameexe.dat" || name === "Scene.pck",
    original: async name => (name === "Gameexe.dat" ? gameexe : scenepck),
    set: (name, bytes) => writtenFiles.set(name, bytes),
    count: () => 2,
  });

  const workerEvents = [];
  class MockWorker {
    constructor(url, opts) {
      workerEvents.push({event: "spawn", url, opts});
      this.listeners = new Map();
    }
    addEventListener(type, fn) {this.listeners.set(type, fn);}
    postMessage(msg) {
      workerEvents.push({event: "post", type: msg.type, wasmURL: msg.wasmURL});
      queueMicrotask(() => {
        this.listeners.get("message")?.({
          data: {type: msg.type, id: msg.id, ok: true, config: 'override_string_encryption = "mdl"\nkey = [1, 2, 3]\n'},
        });
      });
    }
    terminate() {workerEvents.push({event: "terminate"});}
  }

  // 1) Cache miss: offloads to Worker, skips main-thread retrom_resource_key, populates IDB.
  const f1 = await fixture(undefined, {}, {
    Worker: MockWorker,
    indexedDB: mockIndexedDB,
    crypto: globalThis.crypto,
    importMetaUrl: "blob:https://retrom.test/siglus-mjs",
    viewFactory,
  });
  const s1 = await f1.create({engine: "siglus", language: "original", wasmURL: "blob:https://retrom.test/siglus-wasm"});
  assert.equal(workerEvents.filter(e => e.event === "spawn").length, 1);
  assert.equal(workerEvents[0].url, "blob:https://retrom.test/siglus-mjs");
  assert.equal(workerEvents.filter(e => e.event === "terminate").length, 1);
  assert.ok(!f1.calls.includes("resource_key:main"));
  assert.equal(new TextDecoder().decode(f1.writtenFiles.get("key.toml")), 'override_string_encryption = "mdl"\nkey = [1, 2, 3]\n');
  assert.equal(idbStore.size, 1);
  await s1.close();

  // 2) Cache hit: reuses IndexedDB entry without spawning Worker or calling main-thread recovery.
  workerEvents.length = 0;
  const f2 = await fixture(undefined, {}, {
    Worker: MockWorker,
    indexedDB: mockIndexedDB,
    crypto: globalThis.crypto,
    importMetaUrl: "blob:https://retrom.test/siglus-mjs",
    viewFactory,
  });
  const s2 = await f2.create({engine: "siglus", language: "original", wasmURL: "blob:https://retrom.test/siglus-wasm"});
  assert.equal(workerEvents.length, 0);
  assert.ok(!f2.calls.includes("resource_key:main"));
  assert.equal(new TextDecoder().decode(f2.writtenFiles.get("key.toml")), 'override_string_encryption = "mdl"\nkey = [1, 2, 3]\n');
  await s2.close();

  // 3) Worker error fallback: seamlessly falls back to main-thread retrom_resource_key.
  idbStore.clear();
  class FailingWorker {
    constructor() {this.listeners = new Map();}
    addEventListener(type, fn) {this.listeners.set(type, fn);}
    postMessage() {queueMicrotask(() => {this.listeners.get("error")?.(new Error("worker blocked"));});}
    terminate() {}
  }
  const f3 = await fixture(undefined, {}, {
    Worker: FailingWorker,
    indexedDB: mockIndexedDB,
    crypto: globalThis.crypto,
    importMetaUrl: "blob:https://retrom.test/siglus-mjs",
    viewFactory,
    resourceKeyFn: () => 'override_string_encryption = "mdl"\nkey = [9, 8, 7]\n',
  });
  const s3 = await f3.create({engine: "siglus", language: "original", wasmURL: "blob:https://retrom.test/siglus-wasm"});
  assert.ok(f3.calls.includes("resource_key:main"));
  assert.equal(new TextDecoder().decode(f3.writtenFiles.get("key.toml")), 'override_string_encryption = "mdl"\nkey = [9, 8, 7]\n');
  await s3.close();
});

test("drops stale pointer, wheel and key inputs during async readFile stalls while preserving pre-stall releases", async () => {
  let wrappedReadFile = null;
  let resolveRead = null;
  let triggerStall = false;
  const pointerCalls = [];
  const f = await fixture(undefined, {
    step: async () => {
      if (triggerStall) {
        triggerStall = false;
        await wrappedReadFile("Scene.pck", 0, 16);
      }
      return false;
    },
    pointer: (...args) => pointerCalls.push(args),
  }, {
    detailedKeys: true,
    viewFactory: (writtenFiles, readFile) => {
      wrappedReadFile = readFile;
      return {
        exists: () => true,
        count: () => 1,
        set: (name, bytes) => writtenFiles.set(name, bytes),
      };
    },
  });
  const session = await f.create({
    engine: "siglus",
    readFile: () => new Promise(resolve => {resolveRead = resolve;}),
  });
  const noop = () => {};

  // Press ControlLeft before the I/O stall begins.
  f.events.get("keydown")({type: "keydown", code: "ControlLeft", key: "Control", ctrlKey: true, preventDefault: noop});
  await new Promise(r => setTimeout(r, 0));
  assert.ok(f.calls.includes("key:17:true"));

  // Start next frame which suspends on async readFile.
  triggerStall = true;
  f.frame();
  await new Promise(r => setTimeout(r, 0));
  assert.equal(typeof resolveRead, "function");

  f.calls.length = 0;
  pointerCalls.length = 0;

  // Fire stale pointer, wheel, and key inputs during I/O stall.
  f.events.get("pointermove")({type: "pointermove", clientX: 200, clientY: 100, ctrlKey: true, preventDefault: noop});
  f.events.get("pointerdown")({type: "pointerdown", button: 0, clientX: 200, clientY: 100, ctrlKey: true, preventDefault: noop});
  f.events.get("pointerup")({type: "pointerup", button: 0, clientX: 200, clientY: 100, ctrlKey: true, preventDefault: noop});
  f.events.get("wheel")({type: "wheel", deltaY: 120, ctrlKey: true, preventDefault: noop});
  f.events.get("keydown")({type: "keydown", code: "Enter", key: "Enter", ctrlKey: true, preventDefault: noop});
  f.events.get("keyup")({type: "keyup", code: "Enter", key: "Enter", ctrlKey: true, preventDefault: noop});
  f.events.get("keydown")({type: "keydown", code: "Space", key: " ", ctrlKey: true, preventDefault: noop});
  // Release pre-stall held ControlLeft during stall: must pass through!
  f.events.get("keyup")({type: "keyup", code: "ControlLeft", key: "Control", ctrlKey: false, preventDefault: noop});

  // Resolve the slow read and flush the serial queue.
  resolveRead(new Uint8Array(16));
  await new Promise(r => setTimeout(r, 10));

  // Only the pre-stall ControlLeft keyup should have executed (zero stale clicks, wheel, Enter, Space, or text).
  assert.deepEqual(pointerCalls, []);
  assert.deepEqual(f.calls.filter(c => c !== "step"), ["key:17:false"]);

  // Releasing Space (whose keydown was suppressed during stall) after recovery must also be dropped.
  f.calls.length = 0;
  f.events.get("keyup")({type: "keyup", code: "Space", key: " ", ctrlKey: false, preventDefault: noop});
  await new Promise(r => setTimeout(r, 10));
  assert.deepEqual(f.calls, []);

  // Legitimate post-stall click and Enter key work normally.
  f.events.get("pointerdown")({type: "pointerdown", button: 0, clientX: 320, clientY: 240, ctrlKey: false, preventDefault: noop});
  f.events.get("pointerup")({type: "pointerup", button: 0, clientX: 320, clientY: 240, ctrlKey: false, preventDefault: noop});
  f.events.get("keydown")({type: "keydown", code: "Enter", key: "Enter", ctrlKey: false, preventDefault: noop});
  f.events.get("keyup")({type: "keyup", code: "Enter", key: "Enter", ctrlKey: false, preventDefault: noop});
  await new Promise(r => setTimeout(r, 10));
  assert.equal(pointerCalls.length, 2);
  assert.ok(f.calls.includes("key:13:true"));
  assert.ok(f.calls.includes("key:13:false"));

  await session.close();
});
