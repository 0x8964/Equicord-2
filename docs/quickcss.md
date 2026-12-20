# QuickCSS element ids

Phoenix has no DOM and no web class names, so selectors like `[class*="chatContent"]` or `.theme-dark #app-mount` match nothing. QuickCSS and themes reach Phoenix's own elements by the id Phoenix gives them:

```css
:root {
    --background-primary: #1e1e2e;
    --background-secondary: #181825;
    --background-tertiary: #11111b;
    --background-floating: #313244;
    --border-subtle: #45475a;

    --brand-500: #cba6f7;
    --header-primary: #ffffff;
    --text-normal: #cdd6f4;
    --text-muted: #a6adc8;

    --font-primary: "Poppins";
    --font-code: "JetBrains Mono";

    --background-image: url("https://i.imgur.com/haXMPNr.png");
}
```

Ids combine with `>`, descendant selectors, `:hover`, `:focus-within`, `:is`, `:not` and `:where`. An id that repeats, like `#guild` or `#dm-item`, matches every one of them.

Supported properties: `opacity`, `color`, `background` and `background-color`, `border-color`, `border-width`, `border-radius`, `box-shadow` (px lengths), `padding`, `gap`, sizes, `inset`, `position`, `display`, `flex`, `flex-wrap`, `align-items`, `justify-content`, `overflow`, `font-family`, `font-size`, `font-weight`, `font-style`, `line-height`, `transform`, `transition`, `pointer-events`, `z-index` and `grid-template-rows` and `-columns`.

Per-element `font-family` accepts quoted or unquoted family names and comma-separated lists. It selects the first family without a known registration failure and uses inline `SharedString` values up to 23 bytes or interned static values up to 128 bytes. Only the global UI and code stacks receive a second lookup in the native resolver. GPUI handles missing glyphs. Icon, emoji and code faces are protected from general UI font replacement. Text properties (`color`, `font-family`, `font-size`, `font-weight`, `font-style`, `line-height`) inherit from QuickCSS ancestors, and `inherit` and `unset` resolve to the ancestor value when present or keep GPUI's baseline. `font-family: initial` uses `sans-serif`, `font-size` accepts `px` and `rem` (`initial` uses `16px`), `font-weight` accepts numbers from 1 to 1000 and `normal`/`bold` (`initial` uses `400`), `font-style` accepts `normal`, `italic` and `oblique` (`initial` uses `normal`), and `line-height` accepts unitless numbers, `px`, `rem`, `%` and `normal` (`1.2`). `letter-spacing` is parsed when a build exposes that field in `TextStyleRefinement`, which Phoenix 2.0.101989 does not.

User-authored `@font-face` declarations support `font-family` and `src` with `https://` `.ttf`/`.otf` URLs and `local(...)` names, alongside Google Fonts downloads for `--font-primary`, `--font-display`, `--font-headline`, `--font-code`, and per-element `font-family`.

A `font-family` on `*`, `:root`, `html` or `body` (including after `:not`, `:is` or `:where`) is a UI-font directive, the same role as `--font-primary`. `--font-display` and `--font-headline` fill that in when `--font-primary` does not name a custom family. Code stays Discord's monospace unless `--font-code` names another family. Icon and emoji fonts are preserved. On x86-64, `TextSystem::resolve_font` is hooked by default only when its locator and argument checks pass; an unavailable target leaves the native hook off. Set `EQUICORD_DISABLE_FONT_LOADER=1` to disable it. ARM64 font resolution is unsupported.

Pictures need an `https://` URL and work on Windows only for now:

- `background-image: url(...)`, or `background` with a `url(...)` in it, draws behind the element.
- `content: url(...)` replaces what the element shows.
- `background-size` or `object-fit` takes `cover` or `contain`.
- A `linear-gradient` with one colour all the way through tints the picture.

Ids come from Phoenix and can change with a Phoenix update.

[quickcss-keys.md](quickcss-keys.md) lists the ids seen on screen, grouped by where they are, and every id-like string in the binary.

## Example: Midnight

A port of the floating panels from [Midnight](https://github.com/refact0r/midnight-discord) by refact0r (MIT). `gap` does nothing between the panels, so the outer element's padding makes the space and the element inside it carries the outline.

```css
:root {
    --background-primary: hsl(220, 15%, 10%);
    --background-secondary: hsl(220, 15%, 10%);
    --background-tertiary: hsl(220, 15%, 10%);
    --background-floating: hsl(220, 15%, 13%);
    --border-subtle: hsl(220, 15%, 16%);

    --brand-500: #46aec5;
    --header-primary: hsl(220, 45%, 95%);
    --text-normal: hsl(220, 20%, 60%);
    --text-muted: hsl(220, 15%, 40%);

    --font-primary: "Figtree";

    --gap: 12px;
    --radius: 12px;
    --border: hsl(220, 15%, 20%);
    --border-hover: hsl(220, 15%, 30%);
}

#workspace { padding: 0 var(--gap) var(--gap); }
#rail-nav { padding-right: 1px; padding-bottom: 42px;}
#sidebar-nav { padding-right: var(--gap); padding-bottom: 76px; }
#rail { padding-top: 8px; }

#rail, #channels, #user-panels-host, #friends-main, #chat-pane {
    border-width: 1px;
    border-color: var(--border);
    border-radius: var(--radius);
    transition: border-color .2s ease;
}

#rail:hover, #channels:hover, #user-panels-host:hover, #friends-main:hover, #chat-pane:hover {
    border-color: var(--border-hover);
}

```
