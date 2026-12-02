# World map data

For developers updating the network map's bundled data. `countries-110m.geojson` is the country-outline basemap the network map draws offline. It is compiled into the app with `include_bytes!` from `src/features/network/map/basemap.rs`

## Source

- Natural Earth Admin-0 countries at 1:110m (public domain), as packaged by [world-atlas](https://github.com/topojson/world-atlas) 2.0.2 (ISC, see `LICENSE-world-atlas.txt`)
- Input file `countries-110m.json` from the npm package, SHA-256 `2516c915867c7baf18ddec727aec46c315541a07cfb3d79a6559b05d5e94eee8`
- Same data the previous web UI bundled through `world-atlas/countries-110m.json`

## Regenerating

Run from an empty working directory with Node.js installed

```bash
npm pack world-atlas@2.0.2 --ignore-scripts
tar -xzf world-atlas-2.0.2.tgz

# TopoJSON -> GeoJSON with the same converter the web UI used
npx --yes -p topojson-client@3.1.0 topo2geo "countries=raw.geojson" < package/countries-110m.json

# Keep only the country name and round coordinates to 0.001 degrees (about 110 m, well below
# the 1:110m source resolution)
node -e 'const fs=require("fs");const fc=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const r=v=>Array.isArray(v)?v.map(r):Math.round(v*1e3)/1e3;for(const f of fc.features){f.properties={name:f.properties.name};f.geometry.coordinates=r(f.geometry.coordinates);}fs.writeFileSync(process.argv[2],JSON.stringify(fc));' raw.geojson countries-110m.geojson
```

Copy the resulting `countries-110m.geojson` here. Rings that cross the antimeridian (Russia, Fiji, Antarctica) are kept as the converter emits them; the app splits them at load time
