// Run inside the pinned checkout so we can use its own packaging rules.
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import * as Effect from "effect/Effect";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  createStagePatchedDependencies, createStageWorkspaceConfig, pruneCursorSdkBuilds,
  pruneOnnxBindings, resolveFffNativeDependencies,
} from "./build-desktop-artifact.ts";
import { selectCliRuntimeExternalDependencies } from "./lib/cli-external-packages.ts";
import { resolveCatalogDependencies } from "./lib/resolve-catalog.ts";
import root from "../package.json" with { type: "json" };
import server from "../apps/server/package.json" with { type: "json" };

const stage = path.resolve(process.argv[2]);
const os = process.env.TARGET_PLATFORM || process.platform;
const platform = { darwin: "mac", win32: "win", linux: "linux" }[os];
const windows = platform === "win";
const arch = process.env.TARGET_CPU || (windows && process.platform !== "win32" ? "x64" : process.arch);
const cross = os !== process.platform || arch !== process.arch;
const nodeProgram = process.env.TARGET_NODE ?? process.execPath;
const yaml = createRequire(new URL("../apps/server/package.json", import.meta.url))("yaml");
const dest = (file) => path.join(stage, file);

if (process.argv[3] === "prepare") {
  const workspace = yaml.parse(fs.readFileSync("pnpm-workspace.yaml", "utf8"));
  const resolve = (deps) => resolveCatalogDependencies(deps, workspace.catalog, "apps/server");
  const external = selectCliRuntimeExternalDependencies(resolve(server.dependencies));
  const dependencies = {
    ...external,
    ...resolveFffNativeDependencies(platform, arch, external["@ff-labs/fff-node"]),
  };
  const patchedDependencies = createStagePatchedDependencies(workspace.patchedDependencies, dependencies);
  const config = createStageWorkspaceConfig({
    platform, arch, patchedDependencies, 
    // Install scripts would build for this machine instead of the target.
    allowBuilds: cross
      ? Object.fromEntries(Object.keys(workspace.allowBuilds).map((name) => [name, false]))
      : workspace.allowBuilds,
    overrides: resolve(workspace.overrides),
  });
  fs.writeFileSync(dest("package.json"), JSON.stringify({
    private: true, packageManager: root.packageManager, dependencies,
  }));
  fs.writeFileSync(dest("pnpm-workspace.yaml"), yaml.stringify({ ...config, nodeLinker: "hoisted" }));
  fs.cpSync("patches", dest("patches"), { recursive: true });
} else {
  await Effect.runPromise(Effect.all([
    pruneOnnxBindings(stage, platform, arch), pruneCursorSdkBuilds(stage),
  ]).pipe(Effect.provide(NodeServices.layer)));
  const pty = dest("node_modules/node-pty");
  if (cross && windows) {
    // What node-pty's own install script does on Windows.
    const conpty = path.join(pty, "third_party/conpty");
    const [version] = fs.readdirSync(conpty);
    for (const file of ["conpty.dll", "OpenConsole.exe"]) {
      fs.cpSync(path.join(conpty, version, "win10-" + arch, file), path.join(pty, "build/Release/conpty", file));
    }
  }
  const prebuilds = "node_modules/node-pty/prebuilds";
  for (const entry of fs.readdirSync(dest(prebuilds))) {
    if (entry !== os + "-" + arch) fs.rmSync(dest(prebuilds + "/" + entry), { recursive: true });
  }
  // The native bindings are installed now. Keep their runtime JS, binaries and licences.
  for (const entry of ["package.json", "pnpm-workspace.yaml", "pnpm-lock.yaml", "patches",
    "node_modules/.pnpm", "node_modules/.modules.yaml", "node_modules/.pnpm-workspace-state-v1.json",
    "node_modules/node-pty/src", "node_modules/node-pty/scripts", "node_modules/node-pty/third_party",
    "node_modules/zod/src", "node_modules/@yuuang/ffi-rs-win32-ia32-msvc",
    ...fs.globSync(["node_modules/**/.bin", "node_modules/**/*.d.{ts,mts,cts}", "node_modules/**/*.{map,pdb}",
      // For graphics cards. The server runs its models on the CPU only.
      "node_modules/onnxruntime-node/bin/**/{DirectML,dxcompiler}.dll"], { cwd: stage })]) {
    fs.rmSync(dest(entry), { recursive: true, force: true });
  }
  fs.cpSync("apps/server/dist", dest("apps/server/dist"), {
    recursive: true, filter: (file) => !file.endsWith(".map"),
  });
  // The server looks up these three engines by prefix in the web asset directory.
  const assets = dest("apps/server/dist/client/assets");
  fs.mkdirSync(assets, { recursive: true });
  for (const entry of ["docx/dist/generated/edit/docx_edit_bg", "pptx/dist/generated/pptx_wasm_bg",
    "xlsx/dist/generated/xlsx_wasm_bg"]) {
    fs.copyFileSync("apps/server/node_modules/@betteroffice/" + entry + ".wasm",
      path.join(assets, path.basename(entry) + "-native.wasm"));
  }
  const node = dest(windows ? "node.exe" : "node");
  fs.copyFileSync(nodeProgram, node);
  fs.chmodSync(node, 0o755);
  fs.copyFileSync(path.resolve(path.dirname(nodeProgram), windows ? "." : "..", "LICENSE"),
    dest("NODE-LICENSE"));
}
