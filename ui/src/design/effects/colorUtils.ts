/** Parses a `#rgb`/`#rrggbb` CSS colour into linear-space-agnostic [0,1] RGB for shader uniforms. */
export function hexToRgb01(hex: string): [number, number, number] {
  let h = hex.trim().replace("#", "");
  if (h.length === 3) {
    h = h
      .split("")
      .map((c) => c + c)
      .join("");
  }
  const int = Number.parseInt(h, 16);
  if (Number.isNaN(int) || h.length !== 6) return [1, 1, 1];
  return [((int >> 16) & 255) / 255, ((int >> 8) & 255) / 255, (int & 255) / 255];
}
