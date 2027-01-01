# Widgets

Audience: people who want live numbers on their desktop.

A widget is a small always-visible window that shows live system values such as CPU, memory, GPU, network and drives. You manage widgets on the **Widgets** page. Items inside a widget, such as "CPU load", are called items. The CPU Wait, Memory Wait and Disk Wait items show how much time work spends waiting, like the Waiting tab on [Resources](screens.md#resources). On Windows these are estimates, and the item list on the Widgets page marks them "(estimate)".

![The Widgets page](images/widgets-page.png)

![A widget on the desktop](images/widget-desktop.png)

## Add a widget

1. Open **Widgets**.
2. In the Add widget panel choose a layout and a window behavior, then select **Add widget**.

Layouts:

| Layout | Shows |
|---|---|
| Full strip | A horizontal strip of CPU, memory, GPU, network and drive tiles |
| Compact (horizontal) | A single row of key values with tiny sparklines |
| Compact (vertical) | The same values stacked in a narrow column |
| Gauges | Circular gauges for CPU load, memory and GPU load |
| Per-core load | A labelled grid of each CPU core's current load |
| Memory grid | Where RAM goes, as a colour-coded grid with a legend |
| Network map | A world map of the servers this PC talks to |

Window behavior:

| Mode | Behavior |
|---|---|
| Window | An ordinary window |
| Always on top | Stays above other windows. Not available on Wayland, where the option is disabled; see [Always on top on Wayland](#always-on-top-on-wayland) |
| On desktop | Sits on the desktop behind other windows. Not available on some desktops, such as Wayland, where the option is disabled |
| Docked at top | Spans the full width of the top of a display you choose, and other windows and maximized apps stay below it. Not available on Wayland unless XWayland is turned on; see [Dock a widget at the top of a display](#dock-a-widget-at-the-top-of-a-display) |

Widgets use the active [theme](themes.md).

## Resize a widget

Each tile has a header row on top with its title on the left and its current value on the right, so the chart gets the rest of the tile.

Drag a widget's edge to resize it. The tiles rearrange to suit the new shape:

- A wide widget lays its tiles out in a row
- A tall widget stacks them in a column
- A square or large widget arranges them in a grid

Tiles stretch to fill their cells. The widget scrolls only when no grid fits. The smallest size is one tile.

- **Gauges:** the rings resize with the widget. In a small widget the title moves above a small ring
- **Per-core load:** the cells stretch to fill the widget

Full, Compact (horizontal) and Compact (vertical) set the widget's default size and density when you add it. You can resize it freely afterwards.

## Memory grid widget

The Memory grid widget shows the same grid and seven categories as the [Memory tab](screens.md#memory) on the **Resources** page, with the legend below the grid.

![A Memory grid widget](images/widget-memory-grid.png)

Expand the widget's row on the Widgets page to choose what the legend shows after each name. Both switches are on by default, and with both off the legend shows names only:

- **Show percentage:** the category's share of the total physical memory of this PC. Each share is rounded on its own, so they need not add up to exactly 100%
- **Show value:** the size of the category, such as 2.0 GiB

Good to know:

- The smallest size is 380 x 150, so it does not fit in a 48 px bar such as a docked strip
- There are no details on hover. Open the Memory tab for them
- The widget reads memory every 2 seconds, only while a memory grid widget is shown. All memory grid widgets share one reading. The Memory tab reads separately, so both read while both are shown
- If memory data is unavailable, the widget keeps the last grid and shows why at the bottom

## Network map widget

The Network map widget shows the same world map as the Map tab on the **Network** page: one dot per remote server, or per region when there are many, and arcs from your home location. It shows live traffic only, even while the Map tab shows an earlier time.

- The whole world always fits the window. Resize the widget and the map, dots and arcs scale with it
- The map does not pan, zoom or show details on hover. Drag it to move the widget and right-click it for the widget menu. For details, open the Map tab on the Network page
- Without a home location there are no arcs. Set one on the Network page
- Map dots fade in when a server appears and fade out when it goes away. They show instantly when reduced motion is on
- The widget uses the Network page's live data, so it adds no data feed of its own. While a map widget shows, Arcane Uplink keeps receiving live network data even when the Network page is not open
- If live data stops, the widget keeps the last map and shows why at the bottom

## Manage your widgets

The "Your widgets" list shows each widget as Open or Closed and the mode it runs as. Each row starts collapsed, showing only its header. **Open** or **Close** and **Remove** are on the header, so you can use them without expanding the row. Expand a row for the rest. **Remove** asks you to confirm when the widget has items or settings you changed. For each widget you can:

- Open or close it, or remove it
- Rename it; see [Rename a widget](#rename-a-widget)
- Change its window behavior
- Choose the display a docked widget spans
- Turn on "Let clicks pass through to windows below" (click-through)
- Choose which items it shows under "Items to show": switch items on or off, reorder them with the arrow buttons or by dragging, and pick a chart scale (Fixed 0-100% or Automatic) where it applies
- Give each item its own color; see [Item colors](#item-colors)
- Choose network scale and interfaces for network items; see [Network items](#network-items)
- Turn "Smooth animations" on or off; see [Smooth animations](#smooth-animations)

The Resource budget panel shows a plain estimate of what your open widgets cost.

## Rename a widget

Expand the widget's row. The **Name** field is at the top.

1. Type a name of up to 48 characters
2. Press Enter or select **Save**

**Reset** restores the default label, which is the layout name and a number. A widget with a name shows that name in its window title.

## Network items

Under "Items to show", every network interface has its own two items, "<adapter> In" and "<adapter> Out", for example "Ethernet In". "Network In" and "Network Out" add the traffic of several interfaces together.

While a network item is selected, these options appear under Chart scale, next to Temperature range:

- **Network scale:** "Automatic" fits the chart to the traffic shown. "Absolute (0 to link maximum)" draws the chart from no traffic up to the link speed, so the chart shows how full the link is. An interface's own items use that adapter's link speed. "Network In" and "Network Out" use the sum of the interfaces they count
- **Interface pills:** one pill per interface, under "Interfaces added together by Network In and Network Out". Turn a pill on or off to choose which adapters those two items count. At least one pill stays on, so the last one is disabled

Link speeds come from **Settings > Network > Network adapter speed**. An adapter without a setting uses 1 Gbps.

## Smooth animations

"Smooth animations" is on by default for each widget. It eases the rings and scrolls the charts between samples. Turn it off, on the Widgets page or in the widget's right-click menu, to show values as they arrive and use less CPU. Reduced motion in Appearance turns it off for every widget. The Appearance setting "Smooth chart scrolling" only affects charts in the main window.

## Item colors

Each row under "Items to show" has a color button showing the color the item uses now. Press it to open the color picker under the row, and press it again or press Escape to close it.

- **Theme colors:** pick one of the theme's colors with one press. The color is saved as it looks now, so it does not change when you switch themes later
- **H, S and V sliders:** set the hue, saturation and brightness. The preview follows while you drag, and the widget changes when you let go
- **Hex field:** type a color as `#rrggbb` (the `#` is optional). A field with a red border does not hold a valid color and is not applied
- **Reset:** return the item to its default color

The color is used for the item's border and chart in strip layouts, and for the ring in the Gauges layout. A gauge still turns to the warning or danger color when its reading crosses 70% or 90%, and returns to your color when the reading drops again. Removing an item from the widget also removes its color.

## Widget right-click menu

Right-click a widget to open its menu:

- Refresh now (not for the Network map, which is always live)
- Mode: Window, Always on top, On desktop or Docked at top (unavailable modes are greyed out)
- Fit to screen width / Restore width, for the Full strip layout when it is not docked
- Click-through
- Smooth animations
- Widget settings...
- Close widget

![The widget menu](images/widget-menu.png)

## Always on top on Wayland

Wayland does not let apps keep a window above the others, so the Always on top option is disabled there. Two ways to get it:

- Ask the window manager. In KDE Plasma open **System Settings > Window Management > Window Rules**, add a rule, set the window class to `uplink-ui` and add the "Keep above" property with the value Force. Other desktops have similar window rules
- Turn on "Use XWayland so widgets can stay on top" in the Behavior panel on the Widgets page, then restart Arcane Uplink. The whole app then runs through XWayland, so widgets can stay on top and be positioned, but fractional scaling may look blurry and input methods may behave differently. The switch is only offered on a Wayland session, and needs XWayland to be running

## Dock a widget at the top of a display

Docked at top turns a widget into a bar across the top of one display, like a taskbar. Other windows, including maximized apps, stay out of that strip.

1. On the Widgets page, set the widget's window behavior to **Docked at top**
2. Pick a display under **Display**. **Main display** follows whichever display is your main one

The widget keeps its own height and spans the display's full width. While it is docked you cannot drag or resize it; switch to another mode to move it again, and it returns to where it was before. If the chosen display is not connected, the widget docks on the main display and the display stays listed as "not connected" until it is back.

| Platform | Notes |
|---|---|
| Windows | The space is given back when you change the mode, close or remove the widget, hide widgets or quit the app. A full-screen app covers the bar while it runs |
| Linux (X11) | The desktop reserves the strip for as long as the widget is shown. If another display sits directly above the chosen one, the strip is also kept free on that display, because X11 measures reserved space from the edge of the whole screen |
| Linux (Wayland) | Not available: Wayland does not let apps reserve space at the edge of the screen. Turn on "Use XWayland so widgets can stay on top" in the Behavior panel and restart the app to dock widgets |

If the app stops unexpectedly on Windows, the reserved strip is normally released within a few seconds. If it stays empty, restart Windows Explorer or sign out and back in.

## Click-through

Click-through lets mouse clicks pass through a widget to the window below it. While it is on, right-click no longer works on that widget, so its menu is not available. The first time you turn it on in a session, the menu asks you to confirm and tells you how to undo it. To undo it:

- Use **Make widgets interactive** in the [tray menu](tray.md), which appears while any widget is click-through
- Or switch off "Let clicks pass through to windows below" for that widget on the Widgets page

## Widgets and the tray

- **Hide widgets** and **Show widgets** in the tray menu hide or bring back every widget at once
- If closing the window quits the app, your widgets close with it. To keep widgets running, turn on "Closing the window keeps Arcane Uplink running in the tray" in **Settings > OS** and "Keep widgets open while the app is in the tray" on the Widgets page. With that setting off, widgets hide with the main window and return when it is shown
- If the Widgets page says your widgets are hidden, choose Show widgets in the tray menu

## Next steps

- [Tray icon](tray.md)
- [Settings](settings.md)
