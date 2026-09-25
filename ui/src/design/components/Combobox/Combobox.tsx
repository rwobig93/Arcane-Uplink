import { useMemo, useRef, useState, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";

import "./combobox.css";

export interface ComboboxOption {
  value: string;
  label: string;
  description?: string;
}

export interface ComboboxProps {
  id: string;
  options: readonly ComboboxOption[];
  value: string;
  onChange: (value: string) => void;
  ariaLabel?: string;
  placeholder?: string;
  /** When `false` (the default), a committed value must match an option's
   * `value` - typed text that doesn't resolve to an option is rejected and
   * the field reverts to the last committed value. When `true`, typed text
   * with no match is accepted as-is on commit. */
  allowCustomValue?: boolean;
  loading?: boolean;
  emptyMessage?: string;
  className?: string;
}

interface PopupPosition {
  top: number;
  left: number;
  width: number;
}

function labelForValue(options: readonly ComboboxOption[], value: string): string {
  if (!value) return "";
  const match = options.find((option) => option.value === value);
  return match ? match.label : value;
}

function optionId(listboxId: string, index: number): string {
  return `${listboxId}-option-${index}`;
}

/**
 * Searchable single-select. Filters `options` by substring as the user
 * types, but only calls `onChange` when a value is *committed* - selecting
 * an option (click or Enter), or on blur/Enter when `allowCustomValue` is
 * true and the typed text has no match. Escape and an unresolved blur/Enter
 * (when `allowCustomValue` is false) both discard the in-progress edit and
 * restore the display text for the current `value`, mirroring `Modal`'s
 * Escape-to-cancel precedent rather than leaking half-typed text into the
 * caller's state.
 *
 * Follows `Tooltip`'s precedent throughout: the listbox is
 * `createPortal(..., document.body)`, positioned from the input's live
 * `getBoundingClientRect()` at the moment it opens (no effect - `position`
 * is computed directly inside the same handler that decides to open,
 * exactly like Tooltip's `show()`), so it can never be clipped by an
 * ancestor's `overflow` (e.g. `Modal`'s `overflow: auto`) regardless of
 * where the input sits. `open` is itself derived from `position !== null`,
 * the same "state implies visibility" shape Tooltip uses. Being a portal,
 * the listbox is a sibling of `.au-theme-root`, not a descendant - it only
 * themes correctly because `controls.css`'s rules are unscoped and
 * `ThemeProvider` mirrors `--au-color-*` onto `document.documentElement`
 * (14-1/14-20).
 *
 * Re-syncing the displayed text from an externally-changed `value`, and
 * resetting the active (highlighted) option when the dropdown opens or the
 * typed filter changes, are both done as render-time state adjustments
 * (see the React docs' "Adjusting some state when a prop changes") rather
 * than effects - besides matching this codebase's preference for computed
 * values over effect-driven state, it means a real controlled parent's
 * synchronous `onChange` round-trip lands in the very same render pass
 * instead of a visible revert-then-recorrect flicker.
 */
export function Combobox({
  id,
  options,
  value,
  onChange,
  ariaLabel,
  placeholder,
  allowCustomValue = false,
  loading = false,
  emptyMessage = "No matches",
  className,
}: ComboboxProps) {
  const listboxId = `${id}-listbox`;
  const inputRef = useRef<HTMLInputElement | null>(null);

  const [inputValue, setInputValue] = useState(() => labelForValue(options, value));
  const [prevValue, setPrevValue] = useState(value);
  const [position, setPosition] = useState<PopupPosition | null>(null);
  const [activeIndex, setActiveIndex] = useState(-1);

  const open = position !== null;

  if (!open && value !== prevValue) {
    setPrevValue(value);
    setInputValue(labelForValue(options, value));
  }

  const needle = inputValue.trim().toLowerCase();
  const filteredOptions = useMemo(() => {
    if (!needle) return options;
    return options.filter((option) => option.label.toLowerCase().includes(needle));
  }, [options, needle]);

  // Deliberate Up/Down navigation (the key handler below) moves
  // `activeIndex` itself between the points where this fires.
  const filterKey = `${open}:${needle}`;
  const [prevFilterKey, setPrevFilterKey] = useState(filterKey);
  if (filterKey !== prevFilterKey) {
    setPrevFilterKey(filterKey);
    setActiveIndex(open && filteredOptions.length > 0 ? 0 : -1);
  }

  function openDropdown() {
    const rect = inputRef.current?.getBoundingClientRect();
    setPosition(
      rect
        ? { top: rect.bottom + 4, left: rect.left, width: rect.width }
        : { top: 0, left: 0, width: 0 },
    );
  }

  function closeDropdown() {
    setPosition(null);
  }

  function selectOption(option: ComboboxOption) {
    if (option.value !== value) onChange(option.value);
    setInputValue(option.label);
    closeDropdown();
    setActiveIndex(-1);
  }

  function revert() {
    setInputValue(labelForValue(options, value));
    closeDropdown();
    setActiveIndex(-1);
  }

  function commit() {
    if (open && activeIndex >= 0 && filteredOptions[activeIndex]) {
      selectOption(filteredOptions[activeIndex]);
      return;
    }
    const typed = inputValue.trim();
    const matched = options.find((option) => option.label.toLowerCase() === typed.toLowerCase());
    if (matched) {
      selectOption(matched);
      return;
    }
    if (allowCustomValue && typed.length > 0) {
      if (typed !== value) onChange(typed);
      setInputValue(typed);
      closeDropdown();
      setActiveIndex(-1);
      return;
    }
    revert();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    switch (e.key) {
      case "ArrowDown": {
        e.preventDefault();
        if (!open) {
          openDropdown();
          break;
        }
        setActiveIndex((i) =>
          filteredOptions.length === 0 ? -1 : Math.min(filteredOptions.length - 1, i + 1),
        );
        break;
      }
      case "ArrowUp": {
        e.preventDefault();
        if (!open) {
          openDropdown();
          break;
        }
        setActiveIndex((i) => (filteredOptions.length === 0 ? -1 : Math.max(0, i - 1)));
        break;
      }
      case "Enter": {
        e.preventDefault();
        commit();
        break;
      }
      case "Escape": {
        e.preventDefault();
        revert();
        break;
      }
      default:
        break;
    }
  }

  const activeOption = open && activeIndex >= 0 ? filteredOptions[activeIndex] : undefined;

  return (
    <div className={["au-combobox", className].filter(Boolean).join(" ")}>
      <input
        id={id}
        ref={inputRef}
        role="combobox"
        type="text"
        autoComplete="off"
        aria-autocomplete="list"
        aria-expanded={open}
        aria-controls={listboxId}
        aria-activedescendant={activeOption ? optionId(listboxId, activeIndex) : undefined}
        aria-label={ariaLabel}
        placeholder={placeholder}
        className="au-combobox__input"
        value={inputValue}
        onChange={(e) => {
          setInputValue(e.target.value);
          if (!open) openDropdown();
        }}
        onKeyDown={handleKeyDown}
        onBlur={commit}
      />
      {open &&
        position &&
        createPortal(
          <ul
            id={listboxId}
            role="listbox"
            className="au-combobox__listbox"
            style={{ top: position.top, left: position.left, width: position.width }}
            // Keeps focus on the input through a mouse click on an option -
            // otherwise the input's blur (and its commit-on-blur handler)
            // would fire before the option's own click handler does.
            onMouseDown={(e) => e.preventDefault()}
          >
            {loading ? (
              <li className="au-combobox__status" role="presentation">
                Loading…
              </li>
            ) : filteredOptions.length === 0 ? (
              <li className="au-combobox__status" role="presentation">
                {emptyMessage}
              </li>
            ) : (
              filteredOptions.map((option, index) => (
                <li
                  key={option.value}
                  id={optionId(listboxId, index)}
                  role="option"
                  aria-selected={index === activeIndex}
                  className={[
                    "au-combobox__option",
                    index === activeIndex && "au-combobox__option--active",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  onClick={() => selectOption(option)}
                >
                  <span className="au-combobox__option-label">{option.label}</span>
                  {option.description && (
                    <span className="au-combobox__option-description">{option.description}</span>
                  )}
                </li>
              ))
            )}
          </ul>,
          document.body,
        )}
    </div>
  );
}
