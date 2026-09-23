// Build-time check that every asset referenced by the *emitted* ui/dist
// bundle actually exists on disk. Tauri's asset protocol answers any missing
// path with `index.html` at HTTP 200 (not a 404), so a missing bundled file
// is otherwise invisible at runtime - this is how the MapLibre worker
// failure hid for weeks (fixed in
// ui/src/features/network/components/mapSupport.ts). Scans the built output,
// not source, because that is the only place a reference can go stale
// (a chunk renamed/hashed differently, a lazy import path that no longer
// resolves, etc).
//
// Usage: node scripts/check-dist-assets.mjs [distDir]  (default: ui/dist)
// Run via `pnpm --dir ui run check-assets`; wired into `cargo xtask build`
// (xtask/src/main.rs) right after `pnpm build`, and into
// `.gitlab/ci/checks.yml`'s `dist-assets:check` job.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { basename, dirname, extname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));

// Chunk base names (Rollup/Vite default naming: "<name>-<hash>.<ext>") that
// are allowed to contain a `new URL(<computed expression>, import.meta.url)`
// call, because the build cannot resolve a non-literal specifier statically.
// Keyed by base name (not the full hashed filename) so it survives rebuilds,
// mapped to a regex that must match a small window of source around the
// call site (see `context` in extractJsRefs) - i.e. this only disarms the
// check for the SPECIFIC recognised vendored-library idiom below, not for
// any computed `new URL(...)` that happens to land in that chunk. A
// different computed reference in the same chunk still fails. The variable
// name is left to float (`[^,)]*`) since minifiers rename it per build; add
// an entry only when a real emitted chunk needs one.
const COMPUTED_NEW_URL_ALLOWLIST = new Map([
  // maplibre-gl's own worker-loading helper builds a blob URL from an
  // arbitrary caller-supplied specifier at call time:
  // `` `import ${JSON.stringify(new URL(e,import.meta.url).href)}` `` in
  // node_modules/maplibre-gl/dist/maplibre-gl.mjs - not a build-time asset
  // path. Lands in the "NetworkMap" chunk.
  ["NetworkMap", /import\s*\$\{JSON\.stringify\(new\s+URL\([^,)]*,import\.meta\.url\)\.href\)\}/],
  // A bundled dependency's runtime `import.meta.resolve` fallback:
  // `import.meta.resolve?import.meta.resolve(e):new URL(e,import.meta.url).href`
  // resolves an arbitrary caller-supplied module specifier at runtime, not a
  // build-time asset path. Lands in the main entry ("index") chunk.
  [
    "index",
    /import\.meta\.resolve\?import\.meta\.resolve\([^)]*\):new\s+URL\([^,)]*,import\.meta\.url\)\.href/,
  ],
]);

const EXTERNAL_OR_IGNORABLE_RE = /^(?:https?:)?\/\/|^data:|^#|^mailto:/i;

/** Strips a Rollup-style trailing `-<hash>.<ext>` to get the stable chunk name. */
export function chunkBaseName(filename) {
  const match = filename.match(/^(.+)-[0-9A-Za-z_-]{6,12}\.(m?js|css)$/);
  return match ? match[1] : filename;
}

function isExternalOrIgnorable(ref) {
  return !ref || EXTERNAL_OR_IGNORABLE_RE.test(ref);
}

function stripSuffix(ref) {
  return ref.split(/[?#]/)[0];
}

function collectFiles(dir) {
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectFiles(full));
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out;
}

function extractHtmlRefs(text) {
  const refs = [];
  const re = /\b(?:src|href)\s*=\s*(["'])((?:(?!\1).)*)\1/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    const value = m[2];
    if (!isExternalOrIgnorable(value)) refs.push({ kind: "path", value });
  }
  return refs;
}

function extractCssRefs(text) {
  const refs = [];
  const re = /url\(\s*(["']?)([^"')]+)\1\s*\)/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    const value = m[2].trim();
    if (!isExternalOrIgnorable(value)) refs.push({ kind: "path", value });
  }
  return refs;
}

function isRelevantSpecifier(value) {
  return value.startsWith(".") || value.startsWith("/");
}

function extractJsRefs(text) {
  const refs = [];

  // Static `import ... from "spec"` / `export ... from "spec"`, bounded to
  // the same statement (no `;` between the keyword and `from`) so it does
  // not match an unrelated `from:` object property in minified output.
  const fromRe = /\b(?:import|export)\b(?:(?!;)[^'"`])*?\bfrom\s*(["'])((?:(?!\1).)*)\1/g;
  let m;
  while ((m = fromRe.exec(text)) !== null) {
    const value = m[2];
    if (isRelevantSpecifier(value)) refs.push({ kind: "path", value });
  }

  // Bare side-effect `import "spec"`.
  const bareImportRe = /\bimport\s+(["'])((?:(?!\1).)*)\1/g;
  while ((m = bareImportRe.exec(text)) !== null) {
    const value = m[2];
    if (isRelevantSpecifier(value)) refs.push({ kind: "path", value });
  }

  // Dynamic `import("literal")` / `import('literal')` / `` import(`literal`) ``
  // (reject template literals with `${}` interpolation - not a literal).
  const dynamicImportRe = /\bimport\(\s*(["'`])((?:(?!\1)[^\\]|\\.)*)\1\s*\)/g;
  while ((m = dynamicImportRe.exec(text)) !== null) {
    const value = m[2];
    if (m[1] === "`" && value.includes("${")) continue;
    if (isRelevantSpecifier(value)) refs.push({ kind: "path", value });
  }

  // `new URL(<arg>, import.meta.url)` - literal first arg is a checkable
  // path reference; non-literal first arg is a computed reference that
  // needs an allowlist entry. `context` captures a window of source around
  // the call site so the allowlist can match against the recognised
  // vendored-library idiom, not just the chunk it lands in.
  const newUrlRe = /\bnew\s+URL\(\s*([^,]*?)\s*,\s*import\.meta\.url\s*\)/g;
  while ((m = newUrlRe.exec(text)) !== null) {
    const rawArg = m[1];
    const literalMatch = rawArg.match(/^(["'`])((?:(?!\1)[^\\]|\\.)*)\1$/);
    const context = text.slice(
      Math.max(0, m.index - 80),
      Math.min(text.length, m.index + m[0].length + 30),
    );
    if (literalMatch) {
      const value = literalMatch[2];
      if (literalMatch[1] === "`" && value.includes("${")) {
        refs.push({ kind: "computed", raw: rawArg, context });
      } else if (isRelevantSpecifier(value)) {
        refs.push({ kind: "path", value });
      }
    } else {
      refs.push({ kind: "computed", raw: rawArg, context });
    }
  }

  // Bare `/assets/<name>` string literals (any quote style).
  const assetLiteralRe = /(["'`])(\/assets\/(?:(?!\1)[^\\]|\\.)*)\1/g;
  while ((m = assetLiteralRe.exec(text)) !== null) {
    refs.push({ kind: "path", value: m[2] });
  }

  return refs;
}

function resolveRef(rawValue, referencingFile, distRoot) {
  const pathPart = stripSuffix(rawValue);
  if (!pathPart) return null;
  if (pathPart.startsWith("/")) {
    return join(distRoot, pathPart.slice(1));
  }
  return resolve(dirname(referencingFile), pathPart);
}

function relOf(absPath, distRoot) {
  return relative(distRoot, absPath).split("\\").join("/");
}

/**
 * Scans `distDirArg` (default ui/dist) and checks every HTML/JS/CSS asset
 * reference it contains resolves to a real file. Never treats a missing or
 * empty dist directory as success.
 */
export function checkDistAssets(distDirArg) {
  const distDir = resolve(distDirArg ?? join(__dirname, "..", "dist"));

  let stat;
  try {
    stat = statSync(distDir);
  } catch (err) {
    return {
      ok: false,
      errors: [`dist directory not found or unreadable: ${distDir} (${err.message})`],
    };
  }
  if (!stat.isDirectory()) {
    return { ok: false, errors: [`dist path is not a directory: ${distDir}`] };
  }

  let allFiles;
  try {
    allFiles = collectFiles(distDir);
  } catch (err) {
    return { ok: false, errors: [`failed to scan dist directory: ${err.message}`] };
  }
  if (allFiles.length === 0) {
    return { ok: false, errors: [`dist directory is empty: ${distDir}`] };
  }

  const fileSet = new Set(allFiles);
  const missing = [];
  const seen = new Set();
  let filesScanned = 0;
  let referencesChecked = 0;

  for (const file of allFiles) {
    const ext = extname(file).toLowerCase();
    if (ext !== ".html" && ext !== ".htm" && ext !== ".js" && ext !== ".mjs" && ext !== ".css")
      continue;

    let refs;
    try {
      const text = readFileSync(file, "utf8");
      if (ext === ".html" || ext === ".htm") refs = extractHtmlRefs(text);
      else if (ext === ".css") refs = extractCssRefs(text);
      else refs = extractJsRefs(text);
    } catch (err) {
      return { ok: false, errors: [`failed to read ${file}: ${err.message}`] };
    }
    filesScanned++;

    for (const ref of refs) {
      const dedupeKey = `${file}|${ref.kind}|${ref.kind === "computed" ? `${ref.raw}::${ref.context}` : ref.value}`;
      if (seen.has(dedupeKey)) continue;
      seen.add(dedupeKey);
      referencesChecked++;

      if (ref.kind === "computed") {
        const baseName = chunkBaseName(basename(file));
        const allowedPattern = COMPUTED_NEW_URL_ALLOWLIST.get(baseName);
        if (!allowedPattern || !allowedPattern.test(ref.context)) {
          missing.push(
            `${relOf(file, distDir)}: computed new URL(${ref.raw}, import.meta.url) is not allowlisted ` +
              `(chunk "${baseName}") -> add to COMPUTED_NEW_URL_ALLOWLIST in check-dist-assets.mjs if this ` +
              "is a real vendored-library pattern",
          );
        }
        continue;
      }

      const resolved = resolveRef(ref.value, file, distDir);
      if (!resolved) continue;
      if (!fileSet.has(resolved) && !existsAsFile(resolved)) {
        missing.push(
          `${relOf(file, distDir)}: ${ref.value} -> ${relOf(resolved, distDir)} (missing)`,
        );
      }
    }
  }

  return { ok: missing.length === 0, missing, filesScanned, referencesChecked };
}

function existsAsFile(path) {
  try {
    return statSync(path).isFile();
  } catch {
    return false;
  }
}

function runCli(distDirArg) {
  const result = checkDistAssets(distDirArg);
  if (result.errors) {
    for (const line of result.errors) console.error(line);
    return 1;
  }
  if (!result.ok) {
    for (const line of result.missing) console.error(line);
    console.error(`${result.missing.length} missing asset reference(s) found.`);
    return 1;
  }
  console.log(
    `check-dist-assets: ok - scanned ${result.filesScanned} file(s), checked ${result.referencesChecked} reference(s).`,
  );
  return 0;
}

const isMainModule = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMainModule) {
  const distArg = process.argv[2] ? resolve(process.cwd(), process.argv[2]) : undefined;
  process.exit(runCli(distArg));
}
