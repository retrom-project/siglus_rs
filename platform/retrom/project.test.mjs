import assert from "node:assert/strict";
import {test} from "node:test";
import {projectView, resolveOverlayFont} from "./project.mjs";
import {SiglusSaveStore} from "../wasm/siglus_save_store.js";

test("metadata-only CHS mount routes selected ranges to original indexed paths", async () => {
  const paths = ["Scene.pck", "Gameexe.dat", "Scene.chs", "Gameexe.chs", "G00/UI.g00", "G00/UI.g01", "BGM/unused.nwa", "SiglusEngine.exe.bak"];
  const calls = [];
  const view = projectView(paths.map(path => ({path, sizeBytes: 600000})), "chs", async (...args) => {
    calls.push(args); return new Uint8Array(args[2]);
  });
  assert.equal(view.size("SCENE.PCK"), 600000);
  assert.equal(view.exists("g00/ui.g00"), true);
  assert.ok(view.list("").includes("bgm"));
  assert.deepEqual(calls, []);
  await view.readRange("G00\\UI.G00", 20, 40);
  assert.deepEqual(calls.splice(0), [["G00/UI.g01", 20, 40]]);
  assert.equal((await view.original("Scene.pck")).length, 600000);
  assert.deepEqual(calls.splice(0), [["Scene.pck", 0, 262144], ["Scene.pck", 262144, 262144], ["Scene.pck", 524288, 75712]]);
  await view.readRange("scene.pck", 0, 8);
  assert.deepEqual(calls, [["Scene.chs", 0, 8]]);
  assert.throws(() => view.readRange("scene.pck", 599999, 2), /BOUNDS/);
  assert.throws(() => view.readRange("scene.pck", -1, 1), /BOUNDS/);
  assert.throws(() => view.readRange("../scene.pck", 0, 1), /PATH_INVALID/);
});

test("original-language reads and short reads preserve source and error semantics", async () => {
  const view = projectView([{path: "Scene.pck", sizeBytes: 4}, {path: "Scene.chs", sizeBytes: 4}], "original",
    async path => {assert.equal(path, "Scene.pck"); return new Uint8Array(3);});
  await assert.rejects(view.read("SCENE.PCK"), /TRUNCATED/);
});

test("save ranges stay local while portable export awaits only original save files", async () => {
  const calls = [];
  const base = projectView([{path: "SaveData/0001.sav", sizeBytes: 4}, {path: "BGM/unused.nwa", sizeBytes: 100}], "original",
    async (path, offset, length) => {calls.push([path, offset, length]); return Uint8Array.of(1, 2, 3, 4).slice(offset, offset + length);});
  const store = SiglusSaveStore.transient("game:original", base);
  store.write("savedata/0002.sav", Uint8Array.of(5, 6, 7));
  assert.deepEqual(store.readRange("savedata/0002.sav", 1, 2), Uint8Array.of(6, 7));
  assert.equal(store.size("savedata/0001.sav"), 4);
  assert.deepEqual(calls, []);
  const snapshot = await store.export();
  assert.deepEqual(calls, [["SaveData/0001.sav", 0, 4]]);
  const restored = SiglusSaveStore.transient("game:original", base);
  await restored.import(snapshot);
  assert.deepEqual(restored.readRange("savedata/0001.sav", 0, 4), Uint8Array.of(1, 2, 3, 4));
  await store.close(); await restored.close();
});

test("renaming a base save commits only after its asynchronous read succeeds", async () => {
  let finish, failed;
  const base = projectView([{path: "savedata/0001.sav", sizeBytes: 3}], "original",
    () => new Promise((resolve, reject) => {finish = resolve; failed = reject;}));
  const store = SiglusSaveStore.transient("game:original", base);
  const first = store.rename("savedata/0001.sav", "savedata/0002.sav");
  assert.equal(store.exists("savedata/0001.sav"), true);
  assert.equal(store.exists("savedata/0002.sav"), false);
  failed(new Error("range failed")); await assert.rejects(first, /range failed/);
  assert.equal(store.exists("savedata/0001.sav"), true);
  assert.equal(store.exists("savedata/0002.sav"), false);
  const second = store.rename("savedata/0001.sav", "savedata/0002.sav");
  finish(Uint8Array.of(7, 8, 9)); await second;
  assert.equal(store.exists("savedata/0001.sav"), false);
  assert.deepEqual(store.readRange("savedata/0002.sav", 0, 3), Uint8Array.of(7, 8, 9));
  await store.close();
});

test("save store supports custom format and baseSaveDirs for RealLive and AVG32", async () => {
  const base = projectView([{path: "SAVE.SAV", sizeBytes: 8}, {path: "savedata_rs/save000.sav", sizeBytes: 4}], "original",
    async (path, offset, length) => new Uint8Array(length).fill(path.startsWith("SAVE") ? 9 : 3));
  const avg = SiglusSaveStore.transient("game:avg32", base, console.error, {format: "avg32-save-files", baseSaveDirs: []});
  avg.write("SAVE.SAV", Uint8Array.of(1, 2, 3, 4));
  const avgSnap = await avg.export();
  assert.equal(avgSnap.format, "avg32-save-files");
  assert.deepEqual(avgSnap.files.map(f => f.path), ["save.sav"]);
  await avg.close();

  const rl = SiglusSaveStore.transient("game:reallive", base, console.error, {format: "reallive-save-files", baseSaveDirs: ["savedata_rs"]});
  const rlSnap = await rl.export();
  assert.equal(rlSnap.format, "reallive-save-files");
  assert.deepEqual(rlSnap.files.map(f => f.path), ["savedata_rs/save000.sav"]);
  await rl.close();
});

test("projectView isolates .retrom when overlayRoots is empty and shadows base files when active", async () => {
  const files = [
    {path: "GAMEEXE.INI", sizeBytes: 100},
    {path: "TXT/SEEN.TXT", sizeBytes: 500},
    {path: "g00/DCTO001.g00", sizeBytes: 1000},
    {path: ".retrom/patches/reallive_cn.exe/GAMEEXE.gbk", sizeBytes: 120},
    {path: ".retrom/patches/reallive_cn.exe/TXT/SEEN0500.TXT", sizeBytes: 250},
    {path: ".retrom/patches/reallive_cn.exe/g00/DCTO001.g00", sizeBytes: 2000},
    {path: ".retrom/patches/reallive_cn.exe/patch.ttf", sizeBytes: 4096},
    {path: ".retrom/patches/extra/g00/DCTO001.g00", sizeBytes: 3000},
  ];
  const calls = [];
  const reader = async (...args) => {
    calls.push(args);
    return new Uint8Array(args[2]);
  };

  // 1. Empty overlayRoots: zero .retrom visibility.
  const base = projectView(files, "original", reader, []);
  assert.equal(base.exists("GAMEEXE.gbk"), false);
  assert.equal(base.exists("TXT/SEEN0500.TXT"), false);
  assert.equal(base.exists(".retrom/patches/reallive_cn.exe/GAMEEXE.gbk"), false);
  assert.equal(base.list("").includes(".retrom"), false);
  assert.equal(base.size("g00/DCTO001.g00"), 1000);
  assert.equal(base.count(), 3);

  // 2. Single overlay active: overlay entries shadow base paths case-insensitively.
  const patched = projectView(files, "original", reader, [".retrom/patches/reallive_cn.exe"]);
  assert.equal(patched.exists("GAMEEXE.gbk"), true);
  assert.equal(patched.exists("TXT/SEEN0500.TXT"), true);
  assert.equal(patched.size("g00/DCTO001.g00"), 2000);
  assert.equal(patched.list("").includes(".retrom"), false);
  await patched.readRange("g00/dcto001.g00", 0, 16);
  assert.deepEqual(calls.splice(0), [[".retrom/patches/reallive_cn.exe/g00/DCTO001.g00", 0, 16]]);

  // 3. Multi-overlay order: later root overrides earlier root.
  const stacked = projectView(files, "original", reader, [
    ".retrom/patches/reallive_cn.exe",
    ".retrom/patches/extra",
  ]);
  assert.equal(stacked.size("g00/DCTO001.g00"), 3000);
  await stacked.readRange("g00/dcto001.g00", 0, 8);
  assert.deepEqual(calls.splice(0), [[".retrom/patches/extra/g00/DCTO001.g00", 0, 8]]);

  // 4. resolveOverlayFont validation.
  assert.deepEqual(
    resolveOverlayFont(files, [".retrom/patches/reallive_cn.exe"], ".retrom/patches/reallive_cn.exe/PATCH.TTF"),
    {path: ".retrom/patches/reallive_cn.exe/patch.ttf", sizeBytes: 4096},
  );
  assert.throws(
    () => resolveOverlayFont(files, [], ".retrom/patches/reallive_cn.exe/patch.ttf"),
    /SIGLUS_OVERLAY_FONT_OUTSIDE_OVERLAY/,
  );
  assert.throws(
    () => resolveOverlayFont(files, [".retrom/patches/reallive_cn.exe"], "GAMEEXE.INI"),
    /SIGLUS_OVERLAY_FONT_OUTSIDE_OVERLAY/,
  );
  assert.throws(
    () => resolveOverlayFont(files, [".retrom/patches/reallive_cn.exe"], ".retrom/patches/reallive_cn.exe/missing.ttf"),
    /SIGLUS_OVERLAY_FONT_MISSING/,
  );
});
