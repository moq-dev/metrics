import assert from "node:assert/strict";
import { mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import webpack from "webpack";

const here = (relative) => fileURLToPath(new URL(relative, import.meta.url));

/**
 * Bundles the package for a browser and runs the bundle with its assets behind HTTP. A bundler only emits the assets that
 * a literal `new URL("..", import.meta.url)` names, so this fails once `loadGeneratedMetricsWasm` passes a variable.
 */
export async function checkBundle() {
  const out = await mkdtemp(path.join(tmpdir(), "moq-metrics-bundle-"));
  const server = createServer((request, response) => {
    readFile(path.join(out, path.basename(request.url))).then(
      (body) => response.end(body),
      () => { response.statusCode = 404; response.end(); },
    );
  });
  try {
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const stats = await new Promise((resolve, reject) => {
      webpack({
        mode: "production",
        target: "web",
        devtool: false,
        entry: here("./entry.mjs"),
        experiments: { outputModule: true },
        output: { path: out, filename: "bundle.mjs", module: true, publicPath: `http://127.0.0.1:${server.address().port}/` },
        resolve: { alias: { "@moq/metrics$": here("../../dist/index.js") } },
      }, (error, done) => error ? reject(error) : resolve(done));
    });
    assert.ok(!stats.hasErrors(), stats.toString());
    // The `load` of snek, which we don't call, names its assets by a variable. No other module may.
    for (const { moduleName } of stats.toJson().warnings) assert.match(moduleName, /generated\/index\.mjs$/, stats.toString());
    const files = await readdir(out);
    for (const extension of [".wasm", ".json"]) {
      const [name, ...others] = files.filter((file) => file.endsWith(extension));
      assert.ok(name !== undefined && others.length === 0, `the bundle has to have one ${extension} file: ${files}`);
      assert.deepEqual(await readFile(path.join(out, name)), await readFile(here(`../../generated/index${extension}`)));
    }
    await import(path.join(out, "bundle.mjs"));
    assert.deepEqual({ ...globalThis.bundledDestination }, { scope: "tenant", name: "requests" });
  } finally {
    await new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); });
    await rm(out, { recursive: true, force: true });
  }
}
