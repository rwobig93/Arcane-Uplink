import { useId, useState, type ReactNode } from "react";
import "./tabs.css";

export interface TabItem {
  id: string;
  label: ReactNode;
  content: ReactNode;
  disabled?: boolean;
}

export interface TabsProps {
  items: TabItem[];
  defaultActiveId?: string;
  activeId?: string;
  onChange?: (id: string) => void;
}

/** Simple ARIA `tablist`/`tab`/`tabpanel` tabs; controlled or uncontrolled. */
export function Tabs({
  items,
  defaultActiveId,
  activeId: controlledActiveId,
  onChange,
}: TabsProps) {
  const baseId = useId();
  const [uncontrolledActiveId, setUncontrolledActiveId] = useState(defaultActiveId ?? items[0]?.id);
  const activeId = controlledActiveId ?? uncontrolledActiveId;

  const select = (id: string) => {
    setUncontrolledActiveId(id);
    onChange?.(id);
  };

  const activeItem = items.find((i) => i.id === activeId);

  return (
    <div className="au-tabs">
      <div className="au-tabs__list" role="tablist">
        {items.map((item) => (
          <button
            key={item.id}
            id={`${baseId}-tab-${item.id}`}
            role="tab"
            type="button"
            aria-selected={item.id === activeId}
            aria-controls={`${baseId}-panel-${item.id}`}
            disabled={item.disabled}
            className={`au-tabs__tab ${item.id === activeId ? "au-tabs__tab--active" : ""}`}
            onClick={() => select(item.id)}
          >
            {item.label}
          </button>
        ))}
      </div>
      {activeItem && (
        <div
          className="au-tabs__panel"
          role="tabpanel"
          id={`${baseId}-panel-${activeItem.id}`}
          aria-labelledby={`${baseId}-tab-${activeItem.id}`}
        >
          {activeItem.content}
        </div>
      )}
    </div>
  );
}
