import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import {test} from "node:test";
import vm from "node:vm";

const source = await readFile(new URL("./bridge.mjs", import.meta.url), "utf8");

async function fixture(failure, hooks = {}) {
  const contexts = [];
  const events = new Map(), frames = new Map(), calls = [];
  let nextFrame = 0;
  const target = {
    addEventListener(type, handler) {events.set(type, handler);},
    removeEventListener(type) {events.delete(type);},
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
  const context = vm.createContext({AudioContext, Set, Blob, Uint8ClampedArray, failure, hooks, calls, memory, drawn,
    window: target,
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
    export function retrom_resource_key() {return "";}
    export function retrom_clear_text_hook() {calls.push("hook:clear");}
    export function retrom_set_text_hook(bytes) {
      if (failure === "textHook") throw Error("invalid RTXTTHK1");
      calls.push("hook:set:" + bytes.length);
    }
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
      key() {calls.push("key");} text() {calls.push("text");} volume() {calls.push("volume");}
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
      return {exists: () => true, count: () => 0};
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
  const bridge = new vm.SourceTextModule(source, {context, identifier: "bridge.mjs", importModuleDynamically: load});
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
  return {create, contexts, context, AudioContext, calls, events, frames, drawn,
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
  assert.deepEqual(f.calls.slice(0, 5), [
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
  assert.equal(f.calls[0], "hook:clear");
  assert.ok(!f.calls.some(c => c.startsWith("hook:set:")));
  await s1.close();

  f.calls.length = 0;
  const s2 = await f.create({textHook: new Uint8Array([1, 2, 3, 4])});
  assert.deepEqual(f.calls.slice(0, 2), ["hook:clear", "hook:set:4"]);
  await s2.close();

  f.calls.length = 0;
  const ab = new ArrayBuffer(8);
  const s3 = await f.create({engine: "reallive", nls: "auto", language: undefined, textHook: ab});
  assert.deepEqual(f.calls.slice(0, 2), ["hook:clear", "hook:set:8"]);
  assert.ok(f.calls.indexOf("hook:set:8") < f.calls.indexOf("fb:create:reallive:auto"));
  await s3.close();

  const fBad = await fixture();
  await assert.rejects(fBad.create({textHook: new Uint8Array(0)}), /SIGLUS_TEXT_HOOK_INVALID/);
  await assert.rejects(fBad.create({textHook: "bad"}), /SIGLUS_TEXT_HOOK_INVALID/);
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
