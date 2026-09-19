import type { WidgetTypeDefinition, WidgetTypeModule } from "./types";

const KIND_PATTERN = /^[a-z0-9-]{1,48}$/;

/** Lookup of the available widget types, sorted by `order` then label. */
export class WidgetTypeRegistry {
  #types: Map<string, WidgetTypeDefinition>;

  constructor(definitions: Iterable<WidgetTypeDefinition>) {
    this.#types = new Map();
    for (const definition of definitions) {
      if (!KIND_PATTERN.test(definition.kind)) {
        throw new Error(`widget type kind "${definition.kind}" must match ${KIND_PATTERN}`);
      }
      if (this.#types.has(definition.kind)) {
        throw new Error(`widget type kind "${definition.kind}" is registered twice`);
      }
      this.#types.set(definition.kind, definition);
    }
  }

  /** Builds a registry from `import.meta.glob` results. */
  public static fromModules(modules: Record<string, WidgetTypeModule>): WidgetTypeRegistry {
    return new WidgetTypeRegistry(Object.values(modules).map((module) => module.widgetType));
  }

  public get(kind: string): WidgetTypeDefinition | undefined {
    return this.#types.get(kind);
  }

  public list(): WidgetTypeDefinition[] {
    return [...this.#types.values()].sort(
      (a, b) => a.order - b.order || a.label.localeCompare(b.label),
    );
  }
}
