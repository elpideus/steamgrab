#!/usr/bin/env python3
"""Draws SteamGrab's pictures: python3 docs/art/build.py

Needs fonttools and the Adwaita fonts (SIL Open Font License). All text becomes outlines, so the
pictures look the same everywhere. The mark is a game cartridge that is also a USB stick.
"""
import re
import sys
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

DOCS = Path(__file__).resolve().parent.parent
FONTS = Path("/usr/share/fonts/Adwaita")

INK, CREAM = "#17151C", "#F6EFE2"
GOLD, CORAL, TEAL, VIOLET = "#F5B83D", "#EF6B4F", "#36B39B", "#8D7BE8"


def n(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


# --- the cartridge, 176 x 216 -------------------------------------------------------------------

BODY = (
    "M20 0H156A20 20 0 0 1 176 20V148A20 20 0 0 1 156 168H20A20 20 0 0 1 0 148V20A20 20 0 0 1 20 0Z"
)
PLUG = "M44 168H132V208A8 8 0 0 1 124 216H52A8 8 0 0 1 44 208Z"
HOLES = "M62 182H80V200H62ZM96 182H114V200H96Z"
LABEL = "M34 40H142A10 10 0 0 1 152 50V138A10 10 0 0 1 142 148H34A10 10 0 0 1 24 138V50A10 10 0 0 1 34 40Z"
GRIPS = "M60 14H116V20H60ZM60 26H116V32H60Z"
# An arrow with 45 degree sides, as a hole where the label would be.
ARROW = "M74 34H102V84H130L88 126L46 84H74Z"

ICONS = {  # 9 x 9 pixels for the labels
    "heart": "..##.##.. .#######. ######### ######### ######### .#######. ..#####.. ...###... ....#....",
    "sword": ".......## ......### .....###. ....###.. #..###... ####..... .###..... ##.##.... #...#....",
    "ghost": "..#####.. .#######. ##..#..## ##..#..## ######### ######### ######### ######### #.##.##.#",
    "star": "....#.... ...###... ...###... ######### .#######. ..#####.. ..#####.. .###.###. .#.....#.",
    "gem": ".#######. ##.#.#.## ######### .#######. ..#####.. ...###... ....#.... ......... .........",
    "crown": "......... #...#...# ##.###.## ######### ######### #.#.#.#.# ######### ######### .........",
    "ship": "....#.... ...###... ...###... ..##.##.. ..##.##.. .#######. ######### ##.###.## #...#...#",
    "potion": "...###... ....#.... ...###... ..#...#.. .#.....#. .#######. .#######. .#######. ..#####..",
}


def pixels(name, x, y, size):
    rows = ICONS[name].split()
    used = [i for i, r in enumerate(rows) if "#" in r]
    y += (9 - len(used)) / 2 * size - used[0] * size
    return "".join(
        f"M{n(x + m.start() * size)} {n(y + i * size)}h{n(len(m[0]) * size)}v{n(size)}h{n(-len(m[0]) * size)}z"
        for i, r in enumerate(rows)
        for m in re.finditer("#+", r)
    )


def mark(color):
    """One color; the arrow and the holes of the plug are see-through."""
    return f'<path fill="{color}" fill-rule="evenodd" d="{BODY}{ARROW}{PLUG}{HOLES}"/>'


def full(color, icon, label=CREAM, ink=INK):
    return (
        f'<path fill="{color}" fill-rule="evenodd" d="{BODY}{GRIPS}{PLUG}{HOLES}"/>'
        f'<path fill="{label}" d="{LABEL}"/><path fill="{ink}" d="{pixels(icon, 47.5, 53.5, 9)}"/>'
    )


# --- the lettering, drawn with one stroke width -------------------------------------------------


def lettering(h, w, r, s):
    m, top = h / 2, s / 2
    a = lambda x, y, sweep=1: f"A{n(r)} {n(r)} 0 0 {sweep} {n(x)} {n(y)}"
    p = lambda *v: " ".join(n(x) for x in v)
    wide = w * 1.42
    return {
        "S": (w, f"M{p(w + top, 0)}H{n(r)}{a(0, r, 0)}V{n(m - r)}{a(r, m, 0)}H{n(w - r)}{a(w, m + r)}V{n(h - r)}{a(w - r, h)}H{n(-top)}"),
        "T": (w, f"M{p(-top, 0)}H{n(w + top)}M{p(w / 2, 0)}V{n(h + top)}"),
        "E": (w, f"M{p(w + top, 0)}H{n(r)}{a(0, r, 0)}V{n(h - r)}{a(r, h, 0)}H{n(w + top)}M{p(0, m)}H{n(w)}"),
        "A": (w, f"M{p(0, h + top)}V{n(r)}{a(r, 0)}H{n(w - r)}{a(w, r)}V{n(h + top)}M{p(0, h * 0.62)}H{n(w)}"),
        "M": (wide, f"M{p(0, h + top)}V{n(r)}{a(r, 0)}H{n(wide - r)}{a(wide, r)}V{n(h + top)}M{p(wide / 2, 0)}V{n(h * 0.72)}"),
        "G": (w, f"M{p(w + top, 0)}H{n(r)}{a(0, r, 0)}V{n(h - r)}{a(r, h, 0)}H{n(w - r)}{a(w, h - r, 0)}V{n(m)}H{n(w * 0.45)}"),
        "R": (w, f"M{p(0, h + top)}V0H{n(w - r)}{a(w, r)}V{n(m - r)}{a(w - r, m)}H0"),
        "B": (w, f"M{p(0, m)}H{n(w - r)}{a(w, m + r)}V{n(h - r)}{a(w - r, h)}H0V0H{n(w - r)}{a(w, r)}V{n(m - r)}{a(w - r, m)}"),
    }


def wordmark(x, y, height, first, second):
    s = height * 0.2
    h, w = height - s, height * 0.5
    glyphs, out, at = lettering(h, w, height * 0.17, s), [], x + s / 2
    for word, color in (("STEAM", first), ("GRAB", second)):
        d = ""
        for c in word:
            width, path = glyphs[c]
            d += f'<path transform="translate({n(at)} {n(y + s / 2)})" d="{path}"/>'
            if c == "R":  # its leg ends flat on the line
                foot, hip, t = at + w + s / 2, at + w * 0.42 + s / 2, s * 1.16
                leg = f"M{n(hip - t)} {n(y + height / 2)}H{n(hip)}L{n(foot)} {n(y + height)}H{n(foot - t)}Z"
                d += f'<path fill="{color}" stroke="none" d="{leg}"/>'
            at += width + s + height * 0.13
        out.append(f'<g fill="none" stroke="{color}" stroke-width="{n(s)}" stroke-linejoin="miter">{d}</g>')
    return "".join(out), at - s / 2 - height * 0.13


# --- text ---------------------------------------------------------------------------------------


class Face:
    def __init__(self, file, **axes):
        f = TTFont(FONTS / file)
        if "fvar" in f and axes:
            f = instantiateVariableFont(f, axes)
        self.font, self.glyphs, self.cmap = f, f.getGlyphSet(), f.getBestCmap()
        self.em = f["head"].unitsPerEm

    def path(self, text, x, y, size, track=0.0):
        k, pen = size / self.em, SVGPathPen(self.glyphs, ntos=n)
        for c in text:
            g = self.glyphs[self.cmap[ord(c)]]
            g.draw(TransformPen(pen, (k, 0, 0, -k, x, y)))
            x += g.width * k + track
        return pen.getCommands(), x

    def reuse(self, text, x, y, size, color, shared):
        """Like `path`, for text that is shown many times: every letter is drawn once."""
        k, out = size / self.em, ""
        for c in text:
            g = self.glyphs[self.cmap[ord(c)]]
            if c != " ":
                key = (id(self), c)
                if key not in shared:
                    shared[key] = f"g{len(shared)}", self.path(c, 0, 0, size)[0]
                out += f'<use href="#{shared[key][0]}" x="{n(x)}"/>'
            x += g.width * k
        return f'<g fill="{color}" transform="translate(0 {n(y)})">{out}</g>', x


def svg(w, h, title, body, style=""):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {n(w)} {n(h)}" role="img" aria-label="{title}">'
        f"<title>{title}</title>{style}{body}</svg>\n"
    )


# --- the pictures -------------------------------------------------------------------------------


def banner(dark, sans, w=1280, h=460, top=66):
    back, text, soft, empty = (INK, CREAM, "#B9B1C2", "#474252") if dark else (CREAM, INK, "#6A6372", "#CFC5B3")
    accent = GOLD if dark else "#C97F06"
    left, size = 80, 146
    b = f'<rect width="{w}" height="{h}" rx="24" fill="{back}"/>'
    b += f'<g transform="translate({left} {top}) scale({n(size / 216)})">{mark(accent)}</g>'
    x = left + size * 176 / 216 + 38
    letters, _ = wordmark(x, top + 1, 88, text, accent)
    line, _ = sans.path("Your Steam games, on any drive.", x - 1, top + size - 5, 30)
    b += letters + f'<path fill="{soft}" d="{line}"/>'
    # A progress bar made of cartridges.
    row = [(GOLD, "sword"), (CORAL, "heart"), (TEAL, "ghost"), (VIOLET, "gem"), (GOLD, "crown"), (CORAL, "potion"), (TEAL, "ship")]
    count, k = 10, 0.5
    gap = (w - 2 * left - count * 176 * k) / (count - 1)
    y = h - 216 * k - 62
    line = 6
    outline = f'<path fill="none" stroke="{empty}" stroke-width="{line}" d="M20 3H156A17 17 0 0 1 173 20V148A17 17 0 0 1 156 165H20A17 17 0 0 1 3 148V20A17 17 0 0 1 20 3ZM47 168V208A5 5 0 0 0 52 213H124A5 5 0 0 0 129 208V168"/>'
    for i in range(count):
        cart = outline
        if i < len(row):
            cart = full(*row[i]) if dark else full(*row[i], label="#FFFDF8")
        elif i == len(row):
            cart += f'<clipPath id="half"><path d="M0 68H176V216H0Z"/></clipPath><g clip-path="url(#half)">{full(VIOLET, "star", CREAM if dark else "#FFFDF8")}</g>'
        b += f'<g transform="translate({n(left + i * (176 * k + gap))} {n(y)}) scale({k})">{cart}</g>'
    return svg(w, h, "SteamGrab: your Steam games, on any drive", b)


def terminal(mono, bold):
    """A download as it looks in a terminal; the numbers are from a real one."""
    size, w, line, pad = 19, 1080, 30, 30
    shared = {}
    cw = mono.glyphs[mono.cmap[ord("0")]].width * size / mono.em
    white, dim, green, yellow = "#EDE8F2", "#8A8396", "#5FD08F", GOLD
    row = lambda i: 84 + i * line

    def text(parts, i, x=pad):
        out = ""
        for s, color, face in parts:
            d, x = face.reuse(s, x, row(i), size, color, shared)
            out += d
        return out

    def bar(part, done, speed, eta):
        x0, full_, bh = pad + 12 * cw, int(part * 24), 17
        blocks = f'<path fill="{green}" d="M{n(x0)} {n(row(5) - 14)}h{n(full_ * cw)}v{bh}h{n(-full_ * cw)}z"/>'
        blocks += f'<path fill="#3A3545" d="M{n(x0 + full_ * cw)} {n(row(5) - 14)}h{n((24 - full_) * cw)}v{bh}h{n(-(24 - full_) * cw)}z"/>'
        rest = f" {part * 100:5.1f}%  {done} MB / 716 MB  {speed} MB/s  {eta}"
        return text([("Downloading ", white, mono)], 5) + blocks + text([(rest, white, mono)], 5, x0 + 24 * cw)

    command = 'steamgrab "among us" -o /media/cartridge'
    total, typed, steps = 11.0, 1.6, 22
    css, body = [], ""
    show = lambda i, a, b: css.append(
        f"@keyframes k{i}{{0%{{opacity:0}}{n(a / total * 100)}%{{opacity:1}}{n(b / total * 100)}%{{opacity:0}}100%{{opacity:0}}}}"
        f"#k{i}{{animation:k{i} {n(total)}s step-end infinite}}"
    )
    parts = []
    prompt = [("$ ", yellow, bold)]
    for i in range(0, len(command) + 1, 2):  # typing
        a = 0.3 + typed * i / len(command)
        end = 0.3 + typed * (i + 2) / len(command)
        cursor = f'<path fill="{white}" d="M{n(pad + (2 + i) * cw)} {n(row(0) - 16)}h{n(cw)}v22h{n(-cw)}z"/>'
        parts.append((a, end, text([(command[:i], white, mono)], 0, pad + 2 * cw) + cursor, False))
    ready = 0.3 + typed + 0.15
    parts.append((ready, total - 0.2, text([(command, white, mono)], 0, pad + 2 * cw), True))
    info = text([("Among Us", white, bold), (" (945360)", white, mono)], 2)
    info += text([("  + 228988    29.2 MB  windows, shared", white, mono)], 3) + text([("  + 945361     1.2 GB  windows", white, mono)], 4)
    parts.append((ready + 0.5, total - 0.2, info, True))
    start, length = ready + 0.8, 4.2
    for i in range(steps):
        p = (i + 0.5) / steps
        left = 25.5 * (1 - p)
        a = start + length * i / steps
        parts.append((a, start + length * (i + 1) / steps, bar(p, f"{716 * p:3.0f}", f"{26.5 + 3 * ((i * 7) % 5) / 4:.1f}", f"0:{left:02.0f}"), False))
    done = text([("Done.", green, bold), (" 105 files in 25.5 s, downloaded 716 MB (28.1 MB/s)", white, mono)], 5)
    done += text([("/media/cartridge", white, mono)], 6)
    parts.append((start + length, total - 0.2, done, True))
    for i, (a, b, drawing, last) in enumerate(parts):
        show(i, a, b)
        body += f'<g id="k{i}"{"" if last else " opacity=\"0\""}>{drawing}</g>'
    h = row(6) + 30
    frame = f'<rect width="{w}" height="{h}" rx="14" fill="{INK}"/><path fill="#26232E" d="M0 44V14A14 14 0 0 1 14 0H{w - 14}A14 14 0 0 1 {w} 14V44Z"/>'
    frame += "".join(f'<circle cx="{26 + 24 * i}" cy="22" r="7" fill="{c}"/>' for i, c in enumerate((CORAL, GOLD, TEAL)))
    style = f"<style>{''.join(css)}@media (prefers-reduced-motion:reduce){{g{{animation:none!important}}}}</style>"
    body = frame + text(prompt, 0) + body
    letters = "".join(f'<path id="{i}" d="{d}"/>' for i, d in shared.values())
    return svg(w, h, "SteamGrab downloading a game", f"<defs>{letters}</defs>{body}", style)


def main():
    sans = Face("AdwaitaSans-Regular.ttf", wght=500, opsz=28)
    mono, bold = Face("AdwaitaMono-Regular.ttf"), Face("AdwaitaMono-Bold.ttf")
    files = {
        "logo.svg": svg(256, 256, "SteamGrab", f'<g transform="translate(40 20)">{mark(GOLD)}</g>'),
        "banner-dark.svg": banner(True, sans),
        "banner-light.svg": banner(False, sans),
        "terminal.svg": terminal(mono, bold),
        "art/social.svg": banner(True, sans, 1280, 640, 140).replace(' rx="24"', ""),
    }
    for name, data in files.items():
        (DOCS / name).write_text(data)
        print(f"{name}: {len(data) / 1000:.1f} kB")


sys.exit(main())
