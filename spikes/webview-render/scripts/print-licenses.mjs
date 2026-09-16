// Prints the actually-installed licence for each library the spike/design
// system (item 1-4) will depend on, read from each package's own
// package.json rather than assumed - per spike step 12 / plan item 0-2.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, "..");

const packages = ["uplot", "ogl", "@xyflow/react", "maplibre-gl", "deck.gl", "@deck.gl/mapbox", "@deck.gl/layers", "augmented-ui"];

for (const pkg of packages) {
  const pkgJsonPath = join(root, "node_modules", pkg, "package.json");
  try {
    const json = JSON.parse(readFileSync(pkgJsonPath, "utf8"));
    console.log(`${pkg}@${json.version}: ${JSON.stringify(json.license ?? json.licenses)}`);
  } catch (err) {
    console.log(`${pkg}: ERROR reading package.json (${err.message})`);
  }
}
