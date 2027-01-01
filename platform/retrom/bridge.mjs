import {SiglusSaveStore} from "../wasm/siglus_save_store.js";
import {projectView, resolveOverlayFont} from "./project.mjs";

const KEY_CACHE_DB = "retrom-siglus-key-cache";
const KEY_CACHE_STORE = "keys";
const KEY_CACHE_VERSION = 1;
const KEY_WORKER_MSG = "retrom-resource-key";

const isDedicatedWorker = typeof WorkerGlobalScope !== "undefined"
  && typeof self !== "undefined"
  && self instanceof WorkerGlobalScope;

if (isDedicatedWorker) {
  self.addEventListener("message", async event => {
    const data = event?.data;
    if (!data || data.type !== KEY_WORKER_MSG) return;
    const {id, wasmURL, gameexe, scenepck} = data;
    let stage = "init";
    try {
      const {default: init, retrom_resource_key} = await import("./pkg/siglus_scene_vm.js");
      await init({module_or_path: wasmURL});
      stage = "recover";
      const config = retrom_resource_key(gameexe, scenepck);
      self.postMessage({type: KEY_WORKER_MSG, id, ok: true, config});
    } catch (error) {
      self.postMessage({
        type: KEY_WORKER_MSG,
        id,
        ok: false,
        stage,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  });
}

export const abi = "siglus-host-v1";
export async function create(options) {
  const {canvas, files, language, identity, restore, onFailure, onExit} = options;
  const engine = options.engine ?? "siglus";
  if (engine !== "siglus" && engine !== "reallive" && engine !== "avg32") {
    throw new Error("SIGLUS_ENGINE_INVALID");
  }
  const isSiglus = engine === "siglus";
  let revision = 0, acknowledged = restore ? 0 : -1, frames = 0, stopped = false, paused = false, request = 0;
  let lastFrameAt = null;
  const nowMs = () => (typeof performance !== "undefined" && typeof performance.now === "function" ? performance.now() : Date.now());
  const audio = audioContexts();
  let game, store, cancelKeyWorker = null;
  let tail = Promise.resolve(), closing;
  const serial = operation => {
    const result = tail.then(operation); tail = result.catch(() => {}); return result;
  };
  const releases = [];
  const listen = (target, type, handler, options) => {
    target.addEventListener(type, handler, options);
    releases.push(() => target.removeEventListener(type, handler, options));
  };
  const pressed = new Set();
  const buttons = new Set();
  const suppressedKeys = new Set();
  const suppressedButtons = new Set();
  let ioReadDepth = 0, ioStallStart = 0, inStep = false, stepIoStallMs = 0;
  const isIoBusy = () => ioReadDepth > 0;
  const trackedReadFile = typeof options.readFile === "function"
    ? (path, offset, length) => {
        const result = options.readFile(path, offset, length);
        if (result && typeof result.then === "function") {
          if (ioReadDepth === 0) ioStallStart = nowMs();
          ioReadDepth += 1;
          let settled = false;
          const finish = () => {
            if (settled) return;
            settled = true;
            if (ioReadDepth === 0) return;
            ioReadDepth -= 1;
            if (ioReadDepth === 0) {
              const delta = Math.max(0, nowMs() - ioStallStart);
              if (inStep) stepIoStallMs += delta;
            }
          };
          return Promise.resolve(result).finally(finish);
        }
        return result;
      }
    : options.readFile;
  let position = {x: 0, y: 0};
  const releaseInput = async () => {
    suppressedKeys.clear();
    suppressedButtons.clear();
    try {
      for (const key of pressed) await game?.key(key, false);
      for (const button of buttons) await game?.pointer(position.x, position.y, button, false);
    } finally {pressed.clear(); buttons.clear();}
  };
  const close = () => {
    if (closing) return closing;
    stopped = true; cancelAnimationFrame(request);
    try {cancelKeyWorker?.();} catch {} finally {cancelKeyWorker = null;}
    for (const release of releases) release();
    return closing = serial(async () => {
      try {await releaseInput(); await game?.persist(); await store?.close();}
      finally {
        try {await game?.stop();}
        finally {try {game?.free();} finally {await audio.close();}}
      }
    });
  };
  const fail = error => {if (!stopped) {void close().catch(onFailure); onFailure(error);}};
  const input = operation => {void serial(() => {if (!stopped && !paused) return operation();}).catch(fail);};
  try {
    // wasm-bindgen caches AudioContext while evaluating its module. Install
    // lifecycle tracking first, including for its temporary startup context.
    const {
      default: init,
      RetromRenderer,
      RetromGame,
      RetromFramebufferGame,
      retrom_resource_key,
      retrom_set_text_hook,
      retrom_clear_text_hook,
      retrom_set_default_font,
      retrom_clear_default_font,
      retrom_set_language_code,
      launcherAddFont,
      launcherClearFonts,
    } = await import("./pkg/siglus_scene_vm.js");
    const [wasm, defaultFontBytes] = await Promise.all([
      init({module_or_path: options.wasmURL}),
      loadDefaultFontBytes(options),
    ]);
    if (stopped) throw new Error("SIGLUS_ABORTED");
    retrom_clear_default_font?.();
    if (defaultFontBytes) {
      if (typeof retrom_set_default_font !== "function") {
        throw new Error("SIGLUS_FONT_ABI_UNAVAILABLE");
      }
      retrom_set_default_font(defaultFontBytes);
    }
    retrom_clear_text_hook?.();
    if (options.textHook != null) {
      const hookBytes = normalizeBinaryInput(options.textHook);
      if (!hookBytes || !hookBytes.byteLength || typeof retrom_set_text_hook !== "function") {
        throw new Error("SIGLUS_TEXT_HOOK_INVALID");
      }
      retrom_set_text_hook(hookBytes);
    }
    retrom_set_language_code?.(isSiglus && language === "chs" ? "zh" : null);
    const overlayRoots = Array.isArray(options.overlayRoots)
      ? options.overlayRoots.filter(root => typeof root === "string" && root.trim().length > 0)
      : [];
    const overlayFontPath = typeof options.overlayFontPath === "string" && options.overlayFontPath.trim().length > 0
      ? options.overlayFontPath.trim()
      : null;
    const view = projectView(files, isSiglus ? language : "original", trackedReadFile, overlayRoots);
    if (isSiglus && !view.exists("key.toml")) {
      let config = "override_string_encryption = \"mdl\"\n";
      const gameexeDat = [
        "Gameexe.dat", "GameexeEN.dat", "GameexeZH.dat", "GameexeZHTW.dat",
        "GameexeDE.dat", "GameexeES.dat", "GameexeFR.dat", "GameexeID.dat",
      ].find(name => view.exists(name));
      const scenePck = [
        "Scene.pck", "SceneEN.pck", "SceneZH.pck", "SceneZHTW.pck",
        "SceneDE.pck", "SceneES.pck", "SceneFR.pck", "SceneID.pck",
      ].find(name => view.exists(name));
      if (gameexeDat && scenePck) {
        const [gameexeBytes, scenePckBytes] = await Promise.all([
          view.original(gameexeDat),
          view.original(scenePck),
        ]);
        if (stopped) throw new Error("SIGLUS_ABORTED");
        if (!resourcesNeedExeKey(gameexeBytes, scenePckBytes)) {
          config = retrom_resource_key(gameexeBytes, scenePckBytes);
        } else {
          const cacheId = await computeResourceKeyCacheId(gameexeBytes, scenePckBytes);
          const cached = await readCachedResourceKey(cacheId);
          if (cached !== null) {
            config = cached;
          } else {
            const workerResult = await recoverResourceKeyViaWorker(
              options.wasmURL,
              gameexeBytes,
              scenePckBytes,
              cancel => {cancelKeyWorker = cancel;},
            );
            if (stopped) throw new Error("SIGLUS_ABORTED");
            config = workerResult.status === "ok"
              ? workerResult.config
              : retrom_resource_key(gameexeBytes, scenePckBytes);
            await writeCachedResourceKey(cacheId, config);
          }
        }
      }
      view.set("key.toml", new TextEncoder().encode(config));
    }
    const storeConfig = isSiglus
      ? {format: "siglus-save-files", baseSaveDirs: ["savedata"]}
      : engine === "reallive"
        ? {format: "reallive-save-files", baseSaveDirs: ["savedata_rs"]}
        : {format: "avg32-save-files", baseSaveDirs: []};
    store = SiglusSaveStore.transient(identity, view, onFailure, storeConfig);
    if (restore) await store.import(restore);
    store.bind(); globalThis.siglusKnownFileCount = () => view.count();
    const write = globalThis.siglusWriteFile;
    globalThis.siglusWriteFile = (path, bytes) => {write(path, bytes); revision++;};
    const remove = globalThis.siglusRemoveFile;
    globalThis.siglusRemoveFile = path => {remove(path); revision++;};
    const rename = globalThis.siglusRenameFile;
    globalThis.siglusRenameFile = (from, to) => {
      const result = rename(from, to);
      if (result && typeof result.then === "function") return result.then(() => {revision++;});
      revision++;
    };
    let present = () => {};
    let hasSaveProgress = false;
    const refreshProgress = () => {
      if (!isSiglus && game) hasSaveProgress = Boolean(game.has_save_progress());
    };
    if (isSiglus) {
      canvas.getContext("webgl2", {preserveDrawingBuffer: true, alpha: false, antialias: false});
      const renderer = await RetromRenderer.create(canvas);
      game = await RetromGame.create(renderer);
    } else {
      const ctx = canvas.getContext("2d", {alpha: false});
      if (!ctx) throw new Error("SIGLUS_CANVAS_2D_UNAVAILABLE");
      launcherClearFonts?.();
      if (overlayFontPath) {
        const fontEntry = resolveOverlayFont(files, overlayRoots, overlayFontPath);
        const fontBytes = new Uint8Array(fontEntry.sizeBytes);
        for (let offset = 0; offset < fontBytes.length; offset += 256 * 1024) {
          const length = Math.min(256 * 1024, fontBytes.length - offset);
          const part = await options.readFile(fontEntry.path, offset, length);
          if (part.length !== length) throw new Error("SIGLUS_FILE_TRUNCATED");
          fontBytes.set(part, offset);
        }
        launcherAddFont?.(fontBytes);
      }
      game = await RetromFramebufferGame.create(engine, options.nls ?? "auto");
      refreshProgress();
      let imageData = null;
      let lastGeneration = undefined;
      present = () => {
        const w = game.width(), h = game.height();
        if (!w || !h) return;
        const resized = canvas.width !== w || canvas.height !== h;
        if (resized) {
          canvas.width = w; canvas.height = h; imageData = null; lastGeneration = undefined;
        }
        const generation = typeof game.frame_generation === "function" ? game.frame_generation() : undefined;
        if (generation !== undefined && generation === lastGeneration && imageData) {
          if (canvas.style) canvas.style.cursor = game.cursor_visible() ? "" : "none";
          return;
        }
        const ptr = game.frame_ptr(), len = game.frame_len();
        const memory = wasm?.memory;
        if (!ptr || len !== w * h * 4 || !memory) return;
        if (!imageData) imageData = ctx.createImageData(w, h);
        imageData.data.set(new Uint8ClampedArray(memory.buffer, ptr, len));
        ctx.putImageData(imageData, 0, 0);
        lastGeneration = generation;
        if (canvas.style) canvas.style.cursor = game.cursor_visible() ? "" : "none";
      };
    }
    canvas.width = game.width(); canvas.height = game.height();
    const reconcileModifiers = event => {
      const eventCode = event.type === "keydown" || event.type === "keyup" ? keyCode(event.code) : null;
      if (typeof event.ctrlKey === "boolean" && !event.ctrlKey && pressed.has(17) && !(event.type === "keydown" && eventCode === 17)) {
        pressed.delete(17);
        input(() => game.key(17, false));
      }
      if (typeof event.shiftKey === "boolean" && !event.shiftKey && pressed.has(16) && !(event.type === "keydown" && eventCode === 16)) {
        pressed.delete(16);
        input(() => game.key(16, false));
      }
    };
    const move = event => {
      reconcileModifiers(event);
      if (event.type === "pointermove") {
        if (isIoBusy()) return;
      } else if (event.type === "pointerdown") {
        if (isIoBusy()) {
          suppressedButtons.add(event.button);
          return;
        }
        suppressedButtons.delete(event.button);
      } else if (event.type === "pointerup") {
        if (suppressedButtons.delete(event.button)) return;
        if (isIoBusy() && !buttons.has(event.button)) return;
      }
      const rect = canvas.getBoundingClientRect();
      position = {x: (event.clientX - rect.left) * canvas.width / Math.max(1, rect.width),
        y: (event.clientY - rect.top) * canvas.height / Math.max(1, rect.height)};
      if (event.type === "pointerdown") buttons.add(event.button);
      if (event.type === "pointerup") buttons.delete(event.button);
      const {x, y} = position, button = event.type === "pointermove" ? -1 : event.button, down = event.type === "pointerdown";
      input(() => game.pointer(x, y, button, down));
    };
    for (const type of ["pointermove", "pointerdown", "pointerup"]) listen(canvas, type, event => {
      if (stopped || paused) return;
      if (type === "pointerdown") {
        canvas.focus();
        if (event.isTrusted) canvas.setPointerCapture?.(event.pointerId);
        void audio.resume().catch(onFailure);
      }
      move(event); event.preventDefault();
    });
    listen(canvas, "contextmenu", event => event.preventDefault());
    listen(canvas, "wheel", event => {
      reconcileModifiers(event);
      if (isIoBusy()) {
        event.preventDefault();
        return;
      }
      const delta = Math.sign(event.deltaY);
      input(() => game.wheel(delta));
      event.preventDefault();
    }, {passive: false});
    const key = event => {
      if (paused || stopped || event.isComposing) return;
      reconcileModifiers(event);
      const code = keyCode(event.code);
      const down = event.type === "keydown", text = event.key;
      if (down) {
        void audio.resume().catch(onFailure);
        if (isIoBusy()) {
          if (code !== null) {
            if (!pressed.has(code)) suppressedKeys.add(code);
            event.preventDefault();
          }
          return;
        }
        if (code !== null) suppressedKeys.delete(code);
      } else {
        if (code !== null && suppressedKeys.delete(code)) {
          event.preventDefault();
          return;
        }
        if (isIoBusy() && (code === null || !pressed.has(code))) {
          if (code !== null) event.preventDefault();
          return;
        }
      }
      if (down && event.repeat && code !== null && pressed.has(code)) {
        event.preventDefault();
        return;
      }
      if (code !== null) {input(() => game.key(code, down)); if (down) pressed.add(code); else pressed.delete(code); event.preventDefault();}
      if (down && text.length === 1 && !event.ctrlKey && !event.metaKey) input(() => game.text(text));
    };
    listen(window, "keydown", key); listen(window, "keyup", key); listen(window, "blur", () => input(releaseInput));
    if (typeof document !== "undefined") {
      listen(document, "visibilitychange", () => {
        if (document.hidden) input(releaseInput);
      });
    }
    const stepDelta = () => {
      if (isSiglus) return 16;
      const now = nowMs();
      const dt = lastFrameAt === null ? 16 : Math.max(1, Math.min(50, Math.round(now - lastFrameAt)));
      lastFrameAt = now;
      return dt;
    };
    const runStep = async dt => {
      inStep = true;
      stepIoStallMs = 0;
      let exited = false;
      try {
        exited = await game.step(dt);
      } finally {
        inStep = false;
        if (stepIoStallMs > 0 && lastFrameAt !== null) {
          lastFrameAt = Math.min(nowMs(), lastFrameAt + stepIoStallMs);
        }
        stepIoStallMs = 0;
      }
      if (!stopped) {
        present();
        refreshProgress();
      }
      return exited;
    };
    const tick = () => {
      if (stopped || paused) return;
      const dt = stepDelta();
      void serial(() => runStep(dt)).then(exited => {
        frames++;
        if (stopped || paused) return;
        if (exited) {void onExit?.(); return;}
        request = requestAnimationFrame(tick);
      }).catch(fail);
    };
    await serial(() => runStep(stepDelta())); frames++; request = requestAnimationFrame(tick);
    const progress = () => {
      if (!isSiglus) return hasSaveProgress;
      const visit = path => store.list(path).some(child => {
        const name = path + "/" + child;
        return store.exists(name) ? /(?:^|\/)\d+\.sav$/i.test(name) && store.size(name) > 0 : visit(name);
      });
      return visit("savedata");
    };
    return {
      frames: () => frames,
      status: () => ({progress: progress(), revision: String(revision), changed: revision !== acknowledged}),
      acknowledge: captured => {if (String(revision) === captured) acknowledged = revision;},
      export: () => serial(async () => {
        await game.persist();
        refreshProgress();
        return {snapshot: await store.export(), revision: String(revision)};
      }),
      pause: async () => {
        if (stopped || paused) return;
        paused = true; lastFrameAt = null; cancelAnimationFrame(request); await audio.pause();
        await serial(async () => {await releaseInput(); await game.paused(true);});
      },
      resume: async () => {
        if (stopped || !paused) return;
        await serial(async () => {await audio.resume(); await game.paused(false);});
        if (!stopped) {paused = false; lastFrameAt = null; request = requestAnimationFrame(tick);}
      },
      volume: value => {void serial(() => {if (!stopped) return game.volume(value);}).catch(fail);},
      close,
    };
  } catch (error) {await close(); throw error;}
}

function normalizeBinaryInput(raw) {
  if (raw instanceof Uint8Array) return raw;
  if (ArrayBuffer.isView(raw)) return new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength);
  if (raw instanceof ArrayBuffer || Object.prototype.toString.call(raw) === "[object ArrayBuffer]") {
    return new Uint8Array(raw);
  }
  return null;
}

async function loadDefaultFontBytes(options) {
  if (typeof options.loadFont === "function") {
    let raw;
    try {
      raw = await options.loadFont();
    } catch (error) {
      if (error instanceof Error && error.message) throw error;
      throw new Error("SIGLUS_FONT_LOAD_FAILED");
    }
    const bytes = normalizeBinaryInput(raw);
    if (!bytes || !bytes.byteLength) throw new Error("SIGLUS_FONT_LOAD_FAILED");
    return bytes;
  }
  if (typeof options.fontURL === "string" && options.fontURL.trim().length > 0) {
    if (typeof fetch !== "function") throw new Error("SIGLUS_FONT_LOAD_FAILED");
    const response = await fetch(options.fontURL);
    if (!response || !response.ok) throw new Error("SIGLUS_FONT_LOAD_FAILED");
    const bytes = normalizeBinaryInput(await response.arrayBuffer());
    if (!bytes || !bytes.byteLength) throw new Error("SIGLUS_FONT_LOAD_FAILED");
    return bytes;
  }
  return null;
}

function keyCode(code) {
  const keys = {Enter: 13, NumpadEnter: 13, Escape: 27, Space: 32, Backspace: 8, Tab: 9, Delete: 46,
    PageUp: 33, PageDown: 34, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35,
    ShiftLeft: 16, ShiftRight: 16, ControlLeft: 17, ControlRight: 17};
  if (code in keys) return keys[code];
  if (/^Key[A-Z]$/.test(code)) return code.charCodeAt(3);
  if (/^Digit[0-9]$/.test(code)) return code.charCodeAt(5);
  if (/^F(?:[1-9]|1[0-2])$/.test(code)) return 111 + Number(code.slice(1));
  return null;
}

function audioContexts() {
  const Original = globalThis.AudioContext, contexts = new Set();
  if (Original) globalThis.AudioContext = new Proxy(Original, {construct(target, args) {
    const context = Reflect.construct(target, args); contexts.add(context); return context;
  }});
  const action = async method => {
    for (const context of contexts) if (context.state !== "closed") await context[method]();
  };
  return {pause: () => action("suspend"), resume: () => action("resume"), close: async () => {
    try {await action("close");} finally {if (Original) globalThis.AudioContext = Original; contexts.clear();}
  }};
}

function resourcesNeedExeKey(gameexe, scenepck) {
  if (!(gameexe instanceof Uint8Array) || !(scenepck instanceof Uint8Array)) return false;
  if (gameexe.byteLength < 8 || scenepck.byteLength < 88) return false;
  const gView = new DataView(gameexe.buffer, gameexe.byteOffset, gameexe.byteLength);
  const sView = new DataView(scenepck.buffer, scenepck.byteOffset, scenepck.byteLength);
  return gView.getUint32(4, true) !== 0 || sView.getUint32(84, true) !== 0;
}

async function computeResourceKeyCacheId(gameexe, scenepck) {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle || typeof subtle.digest !== "function") return null;
  try {
    const payload = new Uint8Array(8 + gameexe.byteLength + scenepck.byteLength);
    const header = new DataView(payload.buffer);
    header.setUint32(0, gameexe.byteLength, true);
    header.setUint32(4, scenepck.byteLength, true);
    payload.set(gameexe, 8);
    payload.set(scenepck, 8 + gameexe.byteLength);
    const digest = new Uint8Array(await subtle.digest("SHA-256", payload));
    let hex = "v1:";
    for (let i = 0; i < digest.length; i++) hex += digest[i].toString(16).padStart(2, "0");
    return hex;
  } catch {
    return null;
  }
}

function openKeyCacheDb() {
  const idb = globalThis.indexedDB;
  if (!idb || typeof idb.open !== "function") return Promise.resolve(null);
  return new Promise(resolve => {
    let settled = false;
    const finish = value => {if (!settled) {settled = true; resolve(value);}};
    try {
      const req = idb.open(KEY_CACHE_DB, KEY_CACHE_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(KEY_CACHE_STORE)) db.createObjectStore(KEY_CACHE_STORE);
      };
      req.onsuccess = () => finish(req.result);
      req.onerror = () => finish(null);
      req.onblocked = () => finish(null);
    } catch {
      finish(null);
    }
  });
}

async function readCachedResourceKey(cacheId) {
  if (!cacheId) return null;
  const db = await openKeyCacheDb();
  if (!db) return null;
  try {
    return await new Promise(resolve => {
      try {
        const tx = db.transaction(KEY_CACHE_STORE, "readonly");
        const req = tx.objectStore(KEY_CACHE_STORE).get(cacheId);
        req.onsuccess = () => {
          const value = req.result;
          resolve(typeof value === "string" && value.includes("override_string_encryption") ? value : null);
        };
        req.onerror = () => resolve(null);
        tx.onabort = () => resolve(null);
      } catch {
        resolve(null);
      }
    });
  } finally {
    try {db.close();} catch {}
  }
}

async function writeCachedResourceKey(cacheId, config) {
  if (!cacheId || typeof config !== "string") return;
  const db = await openKeyCacheDb();
  if (!db) return;
  try {
    await new Promise(resolve => {
      try {
        const tx = db.transaction(KEY_CACHE_STORE, "readwrite");
        tx.objectStore(KEY_CACHE_STORE).put(config, cacheId);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        resolve();
      }
    });
  } finally {
    try {db.close();} catch {}
  }
}

function resolveAbsoluteUrl(url) {
  if (typeof url !== "string" || !url) return null;
  if (/^(?:blob|https?|data):/i.test(url)) return url;
  try {
    if (typeof URL === "function" && typeof location !== "undefined" && location?.href) {
      return new URL(url, location.href).href;
    }
  } catch {}
  return url;
}

function recoverResourceKeyViaWorker(wasmURL, gameexe, scenepck, setCancel) {
  const WorkerCtor = globalThis.Worker;
  const rawModuleUrl = import.meta.url;
  const moduleUrl = typeof rawModuleUrl === "string" && rawModuleUrl.length > 0 ? rawModuleUrl : null;
  const resolvedWasmURL = resolveAbsoluteUrl(wasmURL);
  if (typeof WorkerCtor !== "function" || !moduleUrl || !resolvedWasmURL) {
    return Promise.resolve({status: "fallback"});
  }
  return new Promise((resolve, reject) => {
    let worker;
    try {
      worker = new WorkerCtor(moduleUrl, {type: "module"});
    } catch {
      resolve({status: "fallback"});
      return;
    }
    const id = 1;
    let settled = false;
    const cleanup = () => {
      setCancel(null);
      try {worker.terminate();} catch {}
    };
    const finish = fn => value => {
      if (settled) return;
      settled = true;
      cleanup();
      fn(value);
    };
    setCancel(() => finish(reject)(new Error("SIGLUS_ABORTED")));
    const onMessage = event => {
      const data = event?.data;
      if (!data || data.type !== KEY_WORKER_MSG || data.id !== id) return;
      if (data.ok && typeof data.config === "string") {
        finish(resolve)({status: "ok", config: data.config});
      } else if (data.stage === "recover") {
        finish(reject)(new Error(data.error || "SIGLUS_KEY_RECOVERY_FAILED"));
      } else {
        finish(resolve)({status: "fallback"});
      }
    };
    const onError = () => finish(resolve)({status: "fallback"});
    worker.addEventListener?.("message", onMessage);
    worker.addEventListener?.("error", onError);
    worker.addEventListener?.("messageerror", onError);
    try {
      worker.postMessage({type: KEY_WORKER_MSG, id, wasmURL: resolvedWasmURL, gameexe, scenepck});
    } catch {
      finish(resolve)({status: "fallback"});
    }
  });
}

if (!isDedicatedWorker) {
  globalThis.retromSiglus = {abi, create};
}
