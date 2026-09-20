import type { ComponentType } from "react";

import { useWidgetFeed } from "../hooks/useWidgetFeed";
import type { WidgetView } from "../lib/types";
import type { WidgetBodyProps } from "../registry/types";

export interface WidgetFeedBodyProps {
  widget: WidgetView;
  /** The widget type's own body - see `registry/types.ts`. */
  Body: ComponentType<WidgetBodyProps>;
}

/**
 * Subscribes to the shared broadcast and renders one widget type's body from
 * it. Split out of `WidgetHost` (item 8-2) so a feed tick re-renders only this
 * subtree: `WidgetFrame`'s drag handle, close button and eight resize edges
 * sit above it and are no longer reconciled once a second.
 */
export function WidgetFeedBody({ widget, Body }: WidgetFeedBodyProps) {
  const feed = useWidgetFeed();

  return (
    <>
      {feed.problem && (
        <p className="au-widget-host__problem" role="status">
          {feed.problem}
        </p>
      )}
      <Body widget={widget} feed={feed} />
    </>
  );
}
