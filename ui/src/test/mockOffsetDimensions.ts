/**
 * jsdom never performs real layout, so `offsetHeight`/`offsetWidth` always
 * report `0` for every element - the dimensions `@tanstack/react-virtual`
 * reads (via `virtual-core`'s `getRect`) to size its scroll viewport.
 * Without this stub, the virtualizer computes a zero-height viewport and
 * renders no rows at all, so any test asserting on real `DataTable` row
 * content needs a non-zero `offsetHeight`/`offsetWidth`. Shared here since
 * multiple features hit this independently (e.g. installs' `InventoryTable`,
 * reachability's `HopTable`).
 */

let originalOffsetHeight: PropertyDescriptor | undefined;
let originalOffsetWidth: PropertyDescriptor | undefined;

/** Stubs `HTMLElement.prototype.offsetHeight`/`offsetWidth` to fixed, non-zero values. */
export function mockOffsetDimensions(height: number, width = 1000): void {
  originalOffsetHeight ??= Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight");
  originalOffsetWidth ??= Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetWidth");
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    value: height,
  });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, value: width });
}

/** Restores `HTMLElement.prototype.offsetHeight`/`offsetWidth` after {@link mockOffsetDimensions}. */
export function restoreOffsetDimensions(): void {
  if (originalOffsetHeight) {
    Object.defineProperty(HTMLElement.prototype, "offsetHeight", originalOffsetHeight);
  }
  if (originalOffsetWidth) {
    Object.defineProperty(HTMLElement.prototype, "offsetWidth", originalOffsetWidth);
  }
}
