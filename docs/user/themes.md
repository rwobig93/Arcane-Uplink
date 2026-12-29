# Themes

Audience: people who want to change how Arcane Uplink looks.

A theme sets the colors, glow and background effects of the app. Open **Settings > Appearance** to change it.

![Settings, Appearance tab](images/settings-appearance.png)

## Switch theme

The Theme panel shows a card for each theme. Click a card to use it right away. Arcane Uplink ships seven themes: Glass (the default), Hacker, Tron, Bubblegum, Arcane, Haze and Dragonfire (black and red with drifting embers).

![The Overview page in the Hacker theme](images/overview-hacker.png)

## Make your own theme

Built-in themes cannot be changed. To get an editable copy:

1. On a theme card choose **Duplicate**.
2. On the copy (marked "Custom") choose **Edit**. The theme editor opens as a dialog over the settings page, and the app behind it shows your changes as you make them. Duplicating a theme opens the same dialog.
3. Change the name and the colors. The editor groups colors by role: Background, Border, Text, Accent, Status, Glow and Focus. Under Effects, "Effect strength" sets how strong every glow and the background animations are (focus rings keep a visible minimum), and "Glass tint" sets how strongly the theme tints the blurred background.
4. Choose **Save**. The editor shows "You have unsaved changes" until you do, and **Revert** drops them. Closing the dialog (the X, Escape or a click outside it) with unsaved changes asks whether to discard them first. The buttons at the bottom stay in view while the colors scroll.

Glass tint is not available unless the blur effect can run, which needs graphics-card rendering (see [Graphics mode](#window-frame-and-graphics-mode)).

Custom themes are JSON files in the `themes` folder inside the app's config folder (see [Troubleshooting](troubleshooting.md#where-files-are)). Themes that cannot be read are listed under "Themes that could not be loaded" with the reason.

## Import, export and delete

- **Import theme...** reads a theme `.json` file. If a theme with the same name exists, the import is renamed
- **Export** on a theme card, or **Export file** in the editor, writes the theme as a `.json` file you can share
- **Delete** in the editor removes a custom theme after you confirm. If it was the active theme, the app switches to Glass

## Window frame and graphics mode

The Window panel on the same tab has two more choices:

- **Interface scale**: see [Settings](settings.md#appearance)
- **Window frame**: "Match theme" draws the window frame in the app theme, "System" uses your operating system's frame. It applies immediately
- **Graphics mode**: Automatic, GPU or Software. Software is slower but works on any computer. Changing it offers to restart the app now or later. The panel shows which mode is currently in use

## Animations and effects

Animations and the animated background effects are set on **Settings > Appearance** as "Animations" and "Background effects". How fast the background moves is set on the same tab as "Background animation speed" (see [Settings](settings.md#appearance)).

## Control fill

Buttons, inputs and chips are drawn slightly see-through over the surface behind them, on every theme. "Control fill" under **Settings > Appearance** sets how much: Glassy, Default or Solid (see [Settings](settings.md#appearance)). Text stays readable at every level.

## Reports

Reachability incident reports follow the theme that is selected when you save them: the HTML report uses its colors, and the PDF stays light for printing and takes only the accent colors, darkened where needed to stay readable on white. See [Reachability](screens.md#reachability).

## Next steps

- [Settings](settings.md)
- [Widgets](widgets.md): widgets use the active theme too
