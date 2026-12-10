// Сборка интерфейса окна: node build.mjs → dist/ (её встраивает tauri, frontendDist). Всё локально, без CDN.
import * as esbuild from "esbuild";
import { cp, rm, mkdir } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "dist");
await rm(out, { recursive: true, force: true });
await mkdir(out, { recursive: true });
await esbuild.build({
  absWorkingDir: here,
  entryPoints: ["src/main.ts"],
  bundle: true,
  format: "esm",
  outdir: out,
  minify: true,
  target: "safari16", // WebKitGTK
  loader: { ".css": "css" },
  legalComments: "none",
  logLevel: "warning",
});
await cp(join(here, "index.html"), join(out, "index.html"));
console.log("интерфейс собран:", out);
