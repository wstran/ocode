"""Takes the README's pictures.

ocode runs in a terminal of its own, keys are typed into it, and what stands on
that terminal is drawn with a real terminal font. So every picture is the
program itself, and taking them again after a change is one command: see the
Dockerfile beside this file.
"""

import base64
import copy
import fcntl
import io
import math
import os
import pathlib
import pty
import re
import select
import shutil
import signal
import struct
import sys
import termios
import time

import pyte
from fontTools.ttLib import TTFont
from PIL import Image, ImageDraw, ImageFont

HERE = pathlib.Path(__file__).parent
FONTS = HERE / "fonts"
FALLBACK = pathlib.Path("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf")
STAGE = pathlib.Path("/tmp/moon-garden")

COLUMNS, ROWS = 106, 28

NIGHT = (10, 14, 39)
EDGE = (48, 53, 88)
TEXT = (223, 228, 255)
MINT = (138, 247, 218)
LAVENDER = (192, 155, 255)

KEYS = {
    "enter": "\r", "esc": "\x1b", "tab": "\t", "up": "\x1b[A", "down": "\x1b[B", "right": "\x1b[C", "left": "\x1b[D",
    "pgup": "\x1b[5~", "pgdn": "\x1b[6~", "home": "\x1b[H", "end": "\x1b[F",
}


class Terminal:
    """A program on a pseudo-terminal, and the screen it has drawn so far."""

    def __init__(self, arguments, cell):
        self.screen = pyte.Screen(COLUMNS, ROWS)
        self.screen.pictures, self.screen.placed = {}, []
        self.stream = pyte.ByteStream(self.screen)
        self.held, self.sending = b"", None
        self.process, self.pipe = pty.fork()

        if self.process == 0:
            os.chdir(STAGE)
            settings = {"HOME": "/tmp/home", "TERM": "xterm-256color", "COLORTERM": "truecolor", "TERM_PROGRAM": "ghostty"}
            try:
                os.execvpe("ocode", ["ocode", *arguments], {**os.environ, **settings})
            finally:
                os._exit(127)

        size = struct.pack("HHHH", ROWS, COLUMNS, COLUMNS * cell[0], ROWS * cell[1])
        fcntl.ioctl(self.pipe, termios.TIOCSWINSZ, size)
        os.kill(self.process, signal.SIGWINCH)

    def watch(self, seconds):
        """Follow what the program draws for a while."""
        end = time.time() + seconds

        while (left := end - time.time()) > 0:
            if not select.select([self.pipe], [], [], left)[0]:
                return

            try:
                self.take(os.read(self.pipe, 1 << 16))
            except OSError:
                return

    def take(self, data):
        data = self.held + data
        cut = data.rfind(b"\x1b_G")
        self.held = data[cut:] if cut >= 0 and b"\x1b\\" not in data[cut:] else b""
        data = data[:len(data) - len(self.held)]

        for part in re.split(rb"(\x1b_G.*?\x1b\\)", data, flags=re.S):
            if part.startswith(b"\x1b_G"):
                keys, _, body = part[3:-2].partition(b";")
                self.graphics(dict(k.split("=") for k in keys.decode().split(",") if k), body)
            else:
                # Private modes pyte does not know would show as text.
                self.stream.feed(re.sub(rb"\x1b\[[<>=][0-9;]*[a-zA-Z]", b"", part))

    def graphics(self, keys, body):
        """The part of kitty's graphics protocol that ocode uses."""
        if self.sending is None or "a" in keys:
            self.sending = (keys, [])

        first, parts = self.sending
        parts.append(body)

        if keys.get("m", "0") == "1":
            return

        self.sending = None
        pictures, number = self.screen.pictures, int(first.get("i", 0))

        if first["a"] == "d":
            self.screen.placed.clear()
        elif first["a"] == "p":
            pictures[number] = (pictures[number][0], int(first["c"]), int(first["r"]))
        elif first["a"] == "T":
            picture = Image.open(io.BytesIO(base64.b64decode(b"".join(parts)))).convert("RGBA")

            if "U" in first:
                pictures[number] = (picture, int(first["c"]), int(first["r"]))
            else:
                at = (self.screen.cursor.x, self.screen.cursor.y)
                self.screen.placed.append((picture, *at, int(first["c"]), int(first["r"])))

    def type(self, step):
        """A key by its name, `ctrl+x`, or text to type as `"text"`."""
        if step.startswith('"'):
            keys = list(step.strip('"'))
        elif step.startswith("ctrl+"):
            keys = [chr(ord(step[5:]) & 31)]
        else:
            keys = [KEYS[step]]

        for key in keys:
            os.write(self.pipe, key.encode())
            self.watch(0.03)

    def close(self):
        os.kill(self.process, signal.SIGKILL)
        os.waitpid(self.process, 0)
        os.close(self.pipe)


class Camera:
    """Draws a screen the way a terminal with Space Mono would."""

    LINES = {"─": "ew", "│": "ns", "╭": "se", "╮": "sw", "╰": "ne", "╯": "nw", "├": "nse", "┤": "nsw", "┬": "sew", "┴": "new", "┼": "nsew"}
    LEFT_BLOCKS = "█▉▊▋▌▍▎▏"

    def __init__(self, size):
        self.size = size
        self.cell = (round(size * 0.612), round(size * 1.481))
        self.base = round(size * 1.12)
        self.margin = round(size * 1.1)

        names = {"": "Regular", "b": "Bold", "i": "Italic", "bi": "BoldItalic"}
        self.fonts = {k: ImageFont.truetype(FONTS / f"SpaceMono-{n}.ttf", size) for k, n in names.items()}
        self.symbols = ImageFont.truetype(FONTS / "SymbolsNerdFontMono-Regular.ttf", size)
        self.fallback = ImageFont.truetype(FALLBACK, round(size * 0.92))
        self.has = set(TTFont(FONTS / "SpaceMono-Regular.ttf").getBestCmap())
        self.shapes, self.fitted = {}, {}

    def shape(self, char):
        """Lines and blocks, drawn to the edges of the cell as terminals do."""
        if char in self.shapes:
            return self.shapes[char]

        fine = 4
        w, h = self.cell[0] * fine, self.cell[1] * fine
        mask = Image.new("L", (w, h), 0)
        draw = ImageDraw.Draw(mask)
        x, y, thick = w / 2, h / 2, max(1, round(self.size / 15)) * fine

        if char in "╭╮╰╯":
            bend = w / 2
            right, below = char in "╭╰", char in "╭╮"
            middle = (x + bend if right else x - bend, y + bend if below else y - bend)
            box = [middle[0] - bend - thick / 2, middle[1] - bend - thick / 2, middle[0] + bend + thick / 2, middle[1] + bend + thick / 2]
            start = {"╭": 180, "╮": 270, "╯": 0, "╰": 90}[char]
            draw.arc(box, start, start + 90, fill=255, width=thick)
            draw.rectangle([x - thick / 2, middle[1], x + thick / 2 - 1, h] if below else [x - thick / 2, 0, x + thick / 2 - 1, middle[1]], fill=255)
        elif char in self.LINES:
            for side in self.LINES[char]:
                draw.rectangle({
                    "n": [x - thick / 2, 0, x + thick / 2 - 1, y + thick / 2 - 1],
                    "s": [x - thick / 2, y - thick / 2, x + thick / 2 - 1, h],
                    "w": [0, y - thick / 2, x + thick / 2 - 1, y + thick / 2 - 1],
                    "e": [x - thick / 2, y - thick / 2, w, y + thick / 2 - 1],
                }[side], fill=255)
        else:
            draw.rectangle([0, 0, w * (8 - self.LEFT_BLOCKS.index(char)) / 8 - 1, h], fill=255)

        self.shapes[char] = mask.resize(self.cell, Image.LANCZOS)

        return self.shapes[char]

    @staticmethod
    def colour(name, default):
        return tuple(bytes.fromhex(name)) if re.fullmatch(r"[0-9a-f]{6}", name) else default

    def strip(self, screen, char, colour):
        """The piece of a picture a placeholder character stands for."""
        number = colour[0] << 16 | colour[1] << 8 | colour[2]
        picture, columns, rows = screen.pictures[number]
        key = (id(picture), columns, rows)

        if key not in self.fitted:
            self.fitted[key] = self.fit(picture, columns, rows)

        row, column = (MARKS.index(mark) for mark in char[1:3])
        x, y = column * self.cell[0], row * self.cell[1]

        return self.fitted[key].crop((x, y, x + self.cell[0], y + self.cell[1]))

    def fit(self, picture, columns, rows):
        box = Image.new("RGBA", (columns * self.cell[0], rows * self.cell[1]))
        scale = min(box.width / picture.width, box.height / picture.height)
        small = picture.resize((round(picture.width * scale), round(picture.height * scale)), Image.LANCZOS)
        box.paste(small, ((box.width - small.width) // 2, (box.height - small.height) // 2))

        return box

    def take(self, screen):
        width, height = self.cell
        view = Image.new("RGB", (COLUMNS * width, ROWS * height), NIGHT)
        draw = ImageDraw.Draw(view)

        for row in range(ROWS):
            for column in range(COLUMNS):
                cell = screen.buffer[row][column]
                x, y = column * width, row * height
                back = self.colour(cell.bg, NIGHT)

                if back != NIGHT:
                    draw.rectangle([x, y, x + width - 1, y + height - 1], fill=back)

        for row in range(ROWS):
            for column in range(COLUMNS):
                cell = screen.buffer[row][column]
                x, y = column * width, row * height

                if cell.data.strip() or cell.underscore or cell.strikethrough:
                    self.write(view, draw, screen, cell, x, y)

        for picture, column, row, columns, rows in screen.placed:
            fitted = self.fit(picture, columns, rows)
            view.paste(fitted, (column * width, row * height), fitted)

        cursor = screen.cursor

        if not cursor.hidden:
            x, y = cursor.x * width, cursor.y * height
            draw.rectangle([x, y, x + width - 1, y + height - 1], fill=MINT)
            under = screen.buffer[cursor.y][cursor.x]

            if ord(under.data[0]) in self.has:
                draw.text((x, y + self.base), under.data, font=self.fonts[""], fill=NIGHT, anchor="ls")

        return self.frame(view)

    def write(self, view, draw, screen, cell, x, y):
        char, colour = cell.data, self.colour(cell.fg, TEXT)

        if char[0] == "\U0010eeee":
            piece = self.strip(screen, char, colour)
            view.paste(piece, (x, y), piece)
        elif char in self.LINES or char in self.LEFT_BLOCKS:
            view.paste(colour, (x, y), self.shape(char))
        elif ord(char[0]) in self.has:
            font = self.fonts["b" * cell.bold + "i" * cell.italics]
            draw.text((x, y + self.base), char, font=font, fill=colour, anchor="ls")
        elif ord(char[0]) >= 0xE000:
            # A symbol may use the empty cell after it.
            draw.text((x, y + self.base), char[0], font=self.symbols, fill=colour, anchor="ls")
        else:
            draw.text((x + self.cell[0] / 2, y + self.base), char[0], font=self.fallback, fill=colour, anchor="ms")

        thick = max(1, round(self.size / 15))

        if cell.underscore:
            draw.rectangle([x, y + self.base + 2 * thick, x + self.cell[0] - 1, y + self.base + 3 * thick - 1], fill=colour)

        if cell.strikethrough:
            line = y + self.base - round(self.size * 0.3)
            draw.rectangle([x, line, x + self.cell[0] - 1, line + thick - 1], fill=colour)

    def frame(self, view):
        """A window around the screen, with round corners and nothing outside."""
        fine, margin = 4, self.margin
        size = (view.width + 2 * margin, view.height + 2 * margin)
        big = (size[0] * fine, size[1] * fine)
        around = [0, 0, big[0] - 1, big[1] - 1]

        cut, line = Image.new("L", big, 0), Image.new("L", big, 0)
        ImageDraw.Draw(cut).rounded_rectangle(around, radius=margin * fine, fill=255)
        ImageDraw.Draw(line).rounded_rectangle(around, radius=margin * fine, outline=255, width=2 * fine)

        window = Image.new("RGBA", size, NIGHT)
        window.paste(view, (margin, margin))
        window.paste(EDGE, (0, 0), line.resize(size, Image.LANCZOS))
        window.putalpha(cut.resize(size, Image.LANCZOS))

        return window


# The marks that number a picture's rows and columns: they are listed once, in
# the program, and read from there.
LIST = re.search(r"const MARKS.*?\];", (HERE / "marks.rs").read_text(), re.S)[0]
MARKS = [chr(int(mark, 16)) for mark in re.findall(r"'\\u\{([0-9a-f]+)\}'", LIST)]


def moon(path):
    """The sample project's own picture: a moon over water, all in digits."""
    font = ImageFont.truetype(FONTS / "SpaceMono-Bold.ttf", 17)
    picture = Image.new("RGB", (1240, 380), NIGHT)
    draw = ImageDraw.Draw(picture)
    columns, rows = 112, 19

    for row in range(rows):
        for column in range(columns):
            x, y = column * 11 + 4, row * 20
            spin = math.sin(column * 12.9898 + row * 78.233) * 43758.5453
            chance = spin - math.floor(spin)
            away, down = (x - 620) / 118, (y - 118) / 118
            bright = 0.0

            if row < 12:
                inside, bite = math.hypot(away, down) < 1, math.hypot(away - 0.5, down + 0.22) < 0.88
                bright = 1.0 - 0.3 * chance if inside and not bite else max(0.0, 0.3 - 0.11 * math.hypot(away, down)) * chance
            else:
                wave = math.sin(column * 0.33 + row * 1.7) * 0.5 + 0.5
                bright = math.exp(-(away / (0.45 + 0.28 * (row - 11))) ** 2) * (0.35 + 0.65 * wave) * (0.5 + 0.5 * chance) + 0.10 * wave

            if bright > 0.05:
                near = column / columns
                hue = [m + (l - m) * near for m, l in zip(MINT, LAVENDER)]
                colour = tuple(round(n + (c - n) * min(1, bright)) for n, c in zip(NIGHT, hue))
                draw.text((x, y), "01"[chance > 0.5], font=font, fill=colour)

    path.parent.mkdir(parents=True, exist_ok=True)
    picture.save(path)


def song(path):
    """An MP3 with tags to read, as far as the inspector looks."""
    tags = {"TIT2": "Light Through Wet Leaves", "TPE1": "The Ghost Ferns", "TALB": "Nobody Is Looking", "TYER": "2026", "TCON": "Ambient"}
    body = b"".join(name.encode() + struct.pack(">I", len(value) + 1) + b"\0\0\0" + value.encode() for name, value in tags.items())
    size = bytes((len(body) >> shift) & 0x7F for shift in (21, 14, 7, 0))
    path.write_bytes(b"ID3\x04\x00\x00" + size + body + bytes(i * 37 % 251 for i in range(2048)))


# Each still: its file, what ocode is started with, and what is typed.
STILLS = [
    ("welcome", ["."], []),
    ("markdown", ["README.md"], ["ctrl+b"]),
    ("editor", ["."], ["enter", "down", "right", "down", "enter", *["down"] * 22, "ctrl+b"]),
    ("find", ["src/garden.rs"], [*["pgdn"] * 2, "ctrl+f", '"self"', *["enter"] * 3]),
    ("styles", ["--style", "."], ["up"] * 2),
    ("inspect", ["song.mp3"], []),
]

# The film: steps to type, and after each how long to look, in seconds.
FILM = [
    ([], 1.4),
    (["enter"], 0.5), (["down"], 0.16), (["down"], 0.16), (["down"], 0.3), (["enter"], 1.9),
    *[(["down"], 0.07)] * 17, ([], 1.9),
    (["ctrl+p"], 1.5), (["ctrl+p"], 0.8),
    (["ctrl+b"], 0.5), (["up"], 0.16), (["up"], 0.3), (["right"], 0.4), (["down"], 0.4), (["enter"], 1.4),
    (["ctrl+f"], 0.3), (['"s"'], 0.12), (['"e"'], 0.12), (['"l"'], 0.12), (['"f"'], 0.5), (["enter"], 0.5), (["enter"], 0.5), (["enter"], 1.4),
]


def still(folder, name, arguments, steps):
    camera = Camera(24)
    terminal = Terminal(arguments, camera.cell)
    terminal.watch(1.4)

    for step in steps:
        terminal.type(step)

    terminal.watch(0.5)
    picture = camera.take(terminal.screen)
    terminal.close()

    # 256 colours are plenty for a screen, and a quarter of the size.
    picture.quantize(256, method=Image.Quantize.FASTOCTREE, dither=Image.Dither.NONE).save(folder / f"{name}.png", optimize=True)


def film(folder):
    camera = Camera(18)
    shots = []

    def shoot(terminal, seconds):
        shots.append((copy.deepcopy(terminal.screen), seconds))

    terminal = Terminal(["."], camera.cell)
    terminal.watch(1.4)

    for steps, seconds in FILM:
        for step in steps:
            terminal.type(step)

        terminal.watch(0.12)
        shoot(terminal, seconds)

    terminal.close()

    # The word forming comes last, so that the film ends where it begins.
    terminal = Terminal(["."], camera.cell)

    for _ in range(14):
        terminal.watch(0.07)
        time.sleep(0.004)
        shoot(terminal, 0.07)

    terminal.close()

    frames = []

    for screen, _ in shots:
        window = camera.take(screen)
        flat = Image.new("RGB", window.size, (13, 17, 23))
        flat.paste(window, (0, 0), window)
        frames.append(flat)

    # One palette for the whole film, or its colours would shimmer.
    sample = Image.new("RGB", (frames[0].width, frames[0].height * 4))

    for i, at in enumerate((0, 5, 22, len(FILM) - 1)):
        sample.paste(frames[at], (0, i * frames[0].height))

    palette = sample.quantize(128, method=Image.Quantize.MEDIANCUT)
    frames = [frame.quantize(palette=palette, dither=Image.Dither.NONE) for frame in frames]
    frames[0].save(
        folder / "demo.gif", save_all=True, append_images=frames[1:], duration=[round(s * 1000) for _, s in shots], loop=0, optimize=True, disposal=1,
    )


if __name__ == "__main__":
    out = pathlib.Path(sys.argv[1])
    only = sys.argv[2:]

    shutil.rmtree(STAGE, ignore_errors=True)
    shutil.copytree(HERE / "garden", STAGE)

    # Under its real name `cargo install --git` would take it for a package of
    # this repository, and ask which of the two is meant.
    (STAGE / "manifest.toml").rename(STAGE / "Cargo.toml")
    moon(STAGE / "docs" / "moon.png")
    song(STAGE / "song.mp3")

    settings = pathlib.Path("/tmp/home/.config/ocode")
    settings.mkdir(parents=True, exist_ok=True)
    (settings / "config").write_text("theme = Lunarpunk\n")

    for name, arguments, steps in STILLS:
        if not only or name in only:
            still(out, name, arguments, steps)

    if not only or "demo" in only:
        film(out)
