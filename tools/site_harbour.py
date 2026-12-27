"""Draws the harbour chart of the website's home page.

    python tools/site_harbour.py        writes website/templates/harbour.svg and
                                        website/style/contours.svg

It needs numpy. Run it after changing something here; the site is built from
the files it writes.

The chart is a topographic map and a sea chart in one. Nothing in it is traced:
the ground is a height field and a depth field, the contours are cut out of
those, the houses find their own places along the streets, and the works, the
ships and the signs are constructed. The same seed always gives the same file.

Order of this file: tools, the ground, the sea, the land, the town, the harbour
works, the ships, the signs, and at the end the sheet that puts them together.
Colours are not here but in website/style/harbour.css. One unit is one pixel on most screens.
"""

import math
import random
from pathlib import Path

import numpy as np

SEED = 1856  # Tórshavn opened to the trade of the world.

# What a visitor can see at most. Most see x from -600 to 840.
LEFT, RIGHT, TOP, BOTTOM = -1080, 1320, 0, 720
QUAY = 640
APRON = 696  # where the quay ends and the town begins
BERTHS = (320, 460)

# The two breakwaters, from the shore to their heads, and the ways of the ships.
NORTH = ((650, 204), (570, 168), (436, 178), (374, 296))
SOUTH = ((650, 576), (566, 612), (444, 604), (382, 492))
WAYS = (
    "M-330 900C-150 640 190 420 380 398C440 390 440 320 548 320",
    "M-330 900C-150 640 190 420 380 406C440 402 460 460 548 460",
)
# About where the two ways are, for whatever has to keep clear of them.
WAY_POINTS = (
    ((-330, 900), (-150, 640), (190, 420), (380, 402)),
    ((380, 402), (440, 400), (450, 390), (548, 390)),
)


# ---- tools: numbers and paths ----------------------------------------------


def short(value, digits):
    """A whole number of tenths (or hundredths) in as few signs as it goes."""
    text = f"{value / 10**digits:.{digits}f}"
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    if text.startswith("0."):
        text = text[1:]
    elif text.startswith("-0."):
        text = "-" + text[2:]
    return "0" if text in ("", "-0", "-") else text


class Pen:
    """Writes path data: relative, rounded without drifting, and short."""

    def __init__(self, digits=1):
        self.digits = digits
        self.parts = []
        self.at = (0, 0)  # where the pen is, in the units it writes
        self.begun = (0, 0)
        self.command = None

    def __str__(self):
        return "".join(self.parts)

    def _grid(self, point):
        scale = 10**self.digits
        return round(float(point[0]) * scale), round(float(point[1]) * scale)

    def _write(self, command, *values):
        follows = command == self.command
        before = self.parts[-1] if follows else ""
        if not follows:
            self.parts.append(command)
        for text in (short(value, self.digits) for value in values):
            apart = before and not text.startswith("-") and not (text.startswith(".") and "." in before)
            self.parts.append((" " if apart else "") + text)
            before = text
        self.command = command

    def move(self, point):
        to = self._grid(point)
        if self.parts:
            self._write("m", to[0] - self.at[0], to[1] - self.at[1])
        else:
            self._write("M", *to)
        self.command = None  # numbers that follow a move would be lines
        self.at = self.begun = to
        return self

    def _line(self, to):
        dx, dy = to[0] - self.at[0], to[1] - self.at[1]
        if not dx and not dy:
            return
        if not dy:
            self._write("h", dx)
        elif not dx:
            self._write("v", dy)
        else:
            self._write("l", dx, dy)
        self.at = to

    def line(self, point):
        self._line(self._grid(point))
        return self

    def close(self):
        self.parts.append("z")
        self.command = None
        self.at = self.begun
        return self

    def poly(self, points, closed=True):
        """Straight lines through the points."""
        grid = [self._grid(p) for p in points]
        if closed and grid[0] == grid[-1]:
            grid.pop()
        self.move(points[0])
        for to in grid[1:]:
            self._line(to)
        return self.close() if closed else self

    def dot(self, point):
        """A line of no length: with round ends it is a dot as wide as the stroke."""
        self.move(point)
        self._write("h", 0)
        return self

    def spline(self, points, closed=False):
        """A smooth line drawn by the points, two numbers for each of them.

        It is a quadratic B-spline. Each `t` mirrors the control point of the
        one before, so what rounding does to one is put right in the next.
        """
        grid = [self._grid(p) for p in points]
        if closed and grid[0] == grid[-1]:
            grid.pop()
        if len(grid) < 4:
            return self.poly(points, closed)
        scale = 10**self.digits
        if closed:
            wanted = grid[1:] + grid[:1]
            begin = ((grid[0][0] + grid[1][0]) // 2, (grid[0][1] + grid[1][1]) // 2)
            self.move((begin[0] / scale, begin[1] / scale))
            following = grid[2:] + grid[:2]
        else:
            self.move(points[0])
            wanted = grid[1:-1]
            following = grid[2:]
        control = wanted[0]
        for index, after in enumerate(following):
            last = index == len(following) - 1
            if last:
                to = self.begun if closed else after
            else:
                to = (round((control[0] + after[0]) / 2), round((control[1] + after[1]) / 2))
            dx, dy = to[0] - self.at[0], to[1] - self.at[1]
            if index:
                self._write("t", dx, dy)
            else:
                self._write("q", control[0] - self.at[0], control[1] - self.at[1], dx, dy)
            self.at = to
            control = (2 * to[0] - control[0], 2 * to[1] - control[1])
        return self.close() if closed else self


def bezier(points, count=60):
    """Points on a cubic curve."""
    t = np.linspace(0, 1, count)[:, None]
    p = np.asarray(points, float)
    return (1 - t) ** 3 * p[0] + 3 * (1 - t) ** 2 * t * p[1] + 3 * (1 - t) * t**2 * p[2] + t**3 * p[3]


def through(points, step=6):
    """A smooth line through the points (Catmull-Rom)."""
    p = np.asarray(points, float)
    if len(p) == 2:
        return evenly(p, step)
    p = np.vstack([2 * p[0] - p[1], p, 2 * p[-1] - p[-2]])
    out = []
    for a, b, c, d in zip(p, p[1:], p[2:], p[3:]):
        out.append(bezier((b, b + (c - a) / 6, c - (d - b) / 6, c), 16)[:-1])
    out.append(p[-2:-1])
    return evenly(np.vstack(out), step)


def lengths(points):
    return np.concatenate([[0], np.cumsum(np.hypot(*np.diff(points, axis=0).T))])


def evenly(points, step):
    """The same line with its points about `step` apart."""
    points = np.asarray(points, float)
    along = lengths(points)
    count = max(2, round(along[-1] / step) + 1)
    at = np.linspace(0, along[-1], count)
    return np.stack([np.interp(at, along, points[:, 0]), np.interp(at, along, points[:, 1])], 1)


def offset(points, distance):
    """The line beside a line. To the right of it, seen along the line."""
    points = np.asarray(points, float)
    ahead = np.gradient(points, axis=0)
    ahead /= np.maximum(np.hypot(ahead[:, 0], ahead[:, 1]), 1e-9)[:, None]
    return points + distance * np.stack([-ahead[:, 1], ahead[:, 0]], 1)


def economical(points, error=0.35, least=2.5, most=26):
    """Fewer points where a line is straight, more where it bends."""
    points = np.asarray(points, float)
    total = lengths(points)[-1]
    if total < 4 * least:
        return points
    dense = evenly(points, 1.5)
    step = total / (len(dense) - 1)
    turn = np.unwrap(np.arctan2(*np.diff(dense, axis=0).T[::-1]))
    bend = np.abs(np.convolve(np.pad(np.diff(turn) / step, 3, mode="edge"), np.ones(5) / 5, "same"))[2:-2]
    room = np.clip(np.sqrt(8 * error / np.maximum(bend, 1e-6)), least, most)
    for order in (range(1, len(room)), range(len(room) - 2, -1, -1)):
        for i in order:
            room[i] = min(room[i], room[i - 1 if order.step > 0 else i + 1] + 0.45 * step)
    room = np.interp(np.linspace(0, 1, len(dense)), np.linspace(0, 1, len(room)), room)
    share = np.concatenate([[0], np.cumsum(step / ((room[1:] + room[:-1]) / 2))])
    count = max(4, math.ceil(share[-1]) + 1)
    at = np.linspace(0, share[-1], count)
    return np.stack([np.interp(at, share, dense[:, 0]), np.interp(at, share, dense[:, 1])], 1)


# ---- tools: fields ---------------------------------------------------------


class Noise:
    """Smooth gradient noise in the plane, about -1 to 1."""

    def __init__(self, seed):
        angle = np.random.default_rng(seed).uniform(0, 2 * math.pi, (256, 256))
        self.gx, self.gy = np.cos(angle), np.sin(angle)

    def once(self, u, v):
        i, j = np.floor(u).astype(int), np.floor(v).astype(int)
        f, g = u - i, v - j

        def corner(di, dj):
            a, b = (i + di) & 255, (j + dj) & 255
            return self.gx[b, a] * (f - di) + self.gy[b, a] * (g - dj)

        s, t = (w * w * w * (w * (w * 6 - 15) + 10) for w in (f, g))
        top = corner(0, 0) * (1 - s) + corner(1, 0) * s
        low = corner(0, 1) * (1 - s) + corner(1, 1) * s
        return 1.5 * (top * (1 - t) + low * t)

    def __call__(self, x, y, size, octaves=4, gain=0.5):
        total, weight, whole = 0, 1, 0
        for octave in range(octaves):
            zoom = 2**octave / size
            total = total + weight * self.once(x * zoom + 31.7 * octave, y * zoom + 17.9 * octave)
            whole += weight
            weight *= gain
        return total / whole


def ease(value, low, high):
    t = np.clip((value - low) / (high - low), 0, 1)
    return t * t * (3 - 2 * t)


def bump(x, y, cx, cy, sx, sy):
    return np.exp(-(((x - cx) / sx) ** 2) - ((y - cy) / sy) ** 2)


def distance(x, y, line):
    """How far each place is from a line of points."""
    best = np.full(np.broadcast(x, y).shape, 1e9)
    for (ax, ay), (bx, by) in zip(line, line[1:]):
        dx, dy = bx - ax, by - ay
        t = np.clip(((x - ax) * dx + (y - ay) * dy) / max(dx * dx + dy * dy, 1e-9), 0, 1)
        best = np.minimum(best, (x - ax - t * dx) ** 2 + (y - ay - t * dy) ** 2)
    return np.sqrt(best)


def inside(x, y, shape):
    hit = np.zeros(np.broadcast(x, y).shape, bool)
    for (ax, ay), (bx, by) in zip(shape, np.roll(shape, -1, 0)):
        crosses = (ay > y) != (by > y)
        hit ^= crosses & (x < (bx - ax) * (y - ay) / (by - ay if by != ay else 1e-9) + ax)
    return hit


def grid(x0, x1, y0, y1, step):
    xs, ys = np.arange(x0, x1 + step, step, float), np.arange(y0, y1 + step, step, float)
    return xs, ys, *np.meshgrid(xs, ys)


class Raster:
    """A function of the plane, worked out once on a grid and read in between."""

    def __init__(self, function, x0, x1, y0, y1, step):
        self.xs, self.ys, x, y = grid(x0, x1, y0, y1, step)
        self.step, self.values = step, function(x, y)

    def __call__(self, x, y):
        u = np.clip((np.asarray(x, float) - self.xs[0]) / self.step, 0, len(self.xs) - 1.001)
        v = np.clip((np.asarray(y, float) - self.ys[0]) / self.step, 0, len(self.ys) - 1.001)
        i, j = u.astype(int), v.astype(int)
        f, g, z = u - i, v - j, self.values
        return (z[j, i] * (1 - f) + z[j, i + 1] * f) * (1 - g) + (z[j + 1, i] * (1 - f) + z[j + 1, i + 1] * f) * g

    def slope(self):
        gy, gx = np.gradient(self.values, self.step)
        return gx, gy


# Which sides of a cell a line goes through, for each way its corners can lie.
CELL = {1: "LT", 2: "TR", 3: "LR", 4: "RB", 6: "TB", 7: "LB", 8: "BL", 9: "TB", 11: "RB", 12: "LR", 13: "TR", 14: "LT",
        5: "LTRB", 10: "TRBL"}


def contours(xs, ys, field, level):
    """The lines along which a field has a value (marching squares)."""
    above = field > level
    code = above[:-1, :-1] * 1 + above[:-1, 1:] * 2 + above[1:, 1:] * 4 + above[1:, :-1] * 8
    links = {}
    for j, i in zip(*np.nonzero((code > 0) & (code < 15))):
        side = {"T": (0, j, i), "B": (0, j + 1, i), "L": (1, j, i), "R": (1, j, i + 1)}
        names = CELL[int(code[j, i])]
        for a, b in (names[k : k + 2] for k in range(0, len(names), 2)):
            links.setdefault(side[a], []).append(side[b])
            links.setdefault(side[b], []).append(side[a])

    def place(edge):
        upright, j, i = edge
        a = field[j, i]
        b = field[j + 1, i] if upright else field[j, i + 1]
        t = (level - a) / (b - a)
        return (xs[i], ys[j] + t * (ys[j + 1] - ys[j])) if upright else (xs[i] + t * (xs[i + 1] - xs[i]), ys[j])

    lines, seen = [], set()
    for start in sorted(links, key=lambda edge: (len(links[edge]), edge)):
        if start in seen:
            continue
        chain, at = [start], start
        seen.add(start)
        while True:
            ahead = [e for e in links[at] if e not in seen]
            if not ahead:
                break
            at = ahead[0]
            seen.add(at)
            chain.append(at)
        points = [place(e) for e in chain]
        if len(chain) > 2 and start in links[at]:
            points.append(points[0])
        if len(points) > 2:
            lines.append(np.array(points))
    return lines


def areas(xs, ys, field, level):
    """The shapes in which a field is above a value, closed at the edge of the grid."""
    closed = field.copy()
    closed[0] = closed[-1] = level - 1
    closed[:, 0] = closed[:, -1] = level - 1
    return contours(xs, ys, closed, level)


def runs(line, keep):
    """The pieces of a line where `keep` holds. A closed line is opened where it does not."""
    if np.all(keep):
        return [line]
    if np.allclose(line[0], line[-1]):
        turn = int(np.argmin(keep))
        line, keep = np.roll(line[:-1], -turn, 0), np.roll(keep[:-1], -turn)
    edges = np.flatnonzero(np.diff(np.concatenate([[False], keep, [False]]).astype(int)))
    return [line[a:b] for a, b in zip(edges[::2], edges[1::2]) if b - a > 3]


def in_view(line, right=RIGHT + 8):
    return (line[:, 0] > LEFT - 8) & (line[:, 0] < right) & (line[:, 1] > TOP - 8) & (line[:, 1] < BOTTOM + 8)


def draw_contours(pen, raster, level, right=RIGHT + 8, least=30, error=0.5, holes=()):
    """Writes the contours of one level, but not outside the picture nor over the numbers in them."""
    for line in contours(raster.xs, raster.ys, raster.values, level):
        if holes:
            line = evenly(line, 2)
        keep = in_view(line, right)
        for hole in holes:
            keep &= np.hypot(*(line - hole).T) > 9
        for piece in runs(line, keep):
            if lengths(piece)[-1] > least:
                pen.spline(economical(piece, error, 3, 28), np.allclose(piece[0], piece[-1]))


def scatter(rng, box, apart, allowed, tries=4000):
    """Places at random that keep their distance from each other."""
    x0, x1, y0, y1 = box
    out = []
    for _ in range(tries):
        p = (rng.uniform(x0, x1), rng.uniform(y0, y1))
        if allowed(*p) and all((p[0] - q[0]) ** 2 + (p[1] - q[1]) ** 2 > apart**2 for q in out):
            out.append(p)
    return out


def turned(points, angle, at=(0, 0)):
    c, s = math.cos(angle), math.sin(angle)
    return [(at[0] + c * x - s * y, at[1] + s * x + c * y) for x, y in points]


# ---- the ground: where land is, how high, and how deep the sea ---------------

rough = Noise(SEED)

north_axis = evenly(bezier(NORTH, 200), 2)
south_axis = evenly(bezier(SOUTH, 200), 2)
way = np.vstack([bezier(WAY_POINTS[0]), bezier(WAY_POINTS[1])[1:]])

# The shore as it would be without any roughness: the coast of the first chart.
SHORE = np.vstack([
    [(1500, -60)],
    bezier(((600, -40), (580, 20), (650, 40), (644, 110)), 24),
    bezier(((644, 110), (641, 144), (640, 160), (640, 190)), 10)[1:],
    [(640, 590)],
    bezier(((640, 590), (640, 630), (686, 640), (680, 690)), 20)[1:],
    bezier(((680, 690), (675, 730), (700, 750), (710, 780)), 10)[1:],
    [(1500, 780)],
])
SKERRIES = (  # where, and how big
    (571, 74, 8), (585, 96, 4.5), (556, 90, 3.5), (577, 48, 3.5), (598, 676, 5.5), (611, 693, 3.6), (590, 660, 3), (632, 712, 4),
)
STREAM = through([
    (1340, 566), (1250, 590), (1170, 566), (1090, 580), (1010, 566), (946, 574),
    (884, 560), (826, 572), (770, 570), (716, 588), (680, 606), (640, 612),
], 5)


def shore(x, y):
    """How far inland a place is; at sea it is less than nothing."""
    field = np.where(inside(x, y, SHORE), 1, -1) * distance(x, y, SHORE)
    wild = np.maximum(ease(y, 188, 150), ease(y, 594, 632))
    field = field + wild * (15 * rough(x, y, 74, 5, 0.6) + 5 * rough(x + 500, y, 17, 2))
    # The two headlands with names, and the mouth of the stream.
    field = field + 17 * bump(x, y, 634, 98, 26, 34) + 78 * bump(x, y, 660, 668, 42, 17)
    field = field - 15 * bump(x, y, 650, 613, 20, 9)
    for sx, sy, r in SKERRIES:
        field = np.maximum(field, r + 3 * rough(x, y, 9, 2) - np.hypot(x - sx, (y - sy) * 1.25))
    return field


# The water between the breakwaters, and on under the quay.
BASIN = np.vstack([north_axis, south_axis[::-1], [(670, 576), (670, 204)]])


def depth(x, y):
    """Metres of water."""
    off = -shore(x, y)
    off = off + 58 * rough(x, y, 330, 3, 0.42) + 11 * rough(x + 90, y, 96, 2)
    sea = 36 * (1 - np.exp(-np.maximum(off, 0) / 300)) + 0.015 * np.maximum(off, 0)
    sea = sea + 0.5 * np.minimum(off, 0)
    # A bank in the north, and the old valley along which the ships come in.
    # Its place is bent, so that it is no target of rings.
    bent = 34 * rough(x + 700, y, 90, 2)
    sea = sea - 14 * bump(x + bent, y + 0.6 * bent, 236, 78, 88, 40)
    sea = sea - 11 * bump(x, y, 40, 668, 120, 46)
    sea = sea + 7 * np.exp(-((distance(x, y, way) / 75) ** 2))
    # Before the entrance the ground is kept deep, and rises to the basin.
    port = np.where(inside(x, y, BASIN), 0, distance(x, y, np.vstack([BASIN, BASIN[:1]])))
    sea = np.minimum(sea, 9 + (0.085 + 0.03 * rough(x, y, 120, 2)) * port + 1.2 * rough(x, y, 60, 2))
    sea = np.where(port == 0, 8.7, sea)
    # The feet of the breakwaters. Inwards they are steep.
    foot = np.minimum(distance(x, y, north_axis), distance(x, y, south_axis)) - 14
    steep = np.where(port == 0, 0.62, 0.25) * (1 + 1.1 * rough(x, y, 62, 3))
    return np.minimum(sea, np.where(x > 652, 99, foot * steep))


HILLS = (  # where, how high, how wide
    (948, -46, 92, 190, 128),
    (1010, 790, 118, 230, 146),
    (786, -60, 46, 84, 96),
    (790, 790, 44, 84, 100),
    (1370, 268, 205, 210, 200),
    (1180, 60, 60, 110, 90),
    (1210, 700, 50, 90, 70),
)


def height(x, y):
    """Metres above the sea."""
    inland = shore(x, y)
    hills = sum(top * bump(x, y, cx, cy, sx, sy) for cx, cy, top, sx, sy in HILLS)
    folds = 1 - 2 * np.abs(rough(x + 300, y, 210, 4, 0.55))
    ground = hills * (0.72 + 0.42 * folds) + 13 * rough(x, y, 120, 3) * ease(hills, 6, 60)
    ground = ground * ease(inland, -30, 130) + 11 * ease(inland, 0, 46) * (1 - bump(x, y, 700, 390, 190, 170))
    ground = ground + 13 * bump(x, y, 668, 96, 30, 34) + 9 * bump(x, y, 716, 664, 34, 40)
    valley = np.exp(-((distance(x, y, STREAM) / 34) ** 2))
    return np.maximum(ground * (1 - 0.62 * valley), 0.5)


sea_floor = Raster(depth, LEFT - 30, 700, TOP - 30, BOTTOM + 30, 4)
hills = Raster(height, 560, RIGHT + 30, TOP - 30, BOTTOM + 30, 4)
coast = Raster(shore, 540, 740, TOP - 30, BOTTOM + 30, 1.5)


# ---- the sea -----------------------------------------------------------------

TINTS = (30, 20, 10, 6, 4, 2)  # each shallower than the one before


def sea_tints():
    out = []
    for level in TINTS:
        pen = Pen()
        for line in areas(sea_floor.xs, sea_floor.ys, -sea_floor.values, -level):
            if lengths(line)[-1] > 40:
                pen.spline(economical(line, 0.4, 3, 28), closed=True)
        out.append(f'<path class="t{level}" d="{pen}"/>')
    return "".join(out)


LEVELS = (2, 4, 6, 8, 10, 13, 16, 20, 25, 30, 40, 50, 60)
DEPTH_LABELS = (
    (10, (330, 180)), (10, (318, 560)), (10, (520, 60)), (20, (258, 170)), (20, (232, 470)), (20, (196, 96)),
    (30, (176, 366)), (40, (-150, 60)),
)


def sea_lines():
    """Depth contours, close together where it is shallow. The bold ones have numbers."""
    fine, index, numbers, marks = Pen(), Pen(), [], []
    for level, near in DEPTH_LABELS:
        at, number = label_on(sea_floor, level, near)
        marks.append((level, at))
        numbers.append(number)
    for level in LEVELS:
        holes = [at for mark, at in marks if mark == level]
        draw_contours(index if level % 10 == 0 else fine, sea_floor, level, right=652, least=46, holes=holes)
    return fine, index, "".join(numbers), [at for _, at in marks]


def label_on(raster, level, near, free=lambda x, y: True):
    """A number in a contour, set along it, where it comes nearest to a place and is free."""
    _, line, i = min(
        ((math.dist(p, near), line, i)
         for line in contours(raster.xs, raster.ys, raster.values, level) for i, p in enumerate(line) if free(*p)),
        key=lambda found: found[0],
    )
    a, b = line[max(0, i - 2)], line[min(len(line) - 1, i + 2)]
    angle = math.degrees(math.atan2(b[1] - a[1], b[0] - a[0]))
    angle = (angle + 90) % 180 - 90
    x, y = line[i]
    under = ' class="band-1"' if -40 < x < 215 else ""
    return (x, y), f'<text transform="translate({x:.0f} {y:.0f})rotate({angle:.0f})"{under}>{level}</text>'


BASIN_SOUNDINGS = ((494, 272), (470, 514))


def soundings(rng, taken):
    """Depths between the contours, clear of everything else."""
    gx, gy = sea_floor.slope()
    steep = Raster(lambda x, y: np.hypot(gx, gy), LEFT - 30, 700, TOP - 30, BOTTOM + 30, 4)
    clear = Raster(lambda x, y: np.min([-shore(x, y) - 16, distance(x, y, way) - 26, distance(x, y, north_axis[::8]) - 30,
                                        distance(x, y, south_axis[::8]) - 30], 0), LEFT, 640, TOP, BOTTOM, 8)

    def free(x, y):
        deep = float(sea_floor(x, y))
        gap = min(abs(deep - level) for level in LEVELS) / max(float(steep(x, y)), 1e-3)
        if deep < 2.5 or gap < 9 or clear(x, y) < 0 or x > 386 and 215 < y < 566:
            return False
        return not any(x0 < x < x1 and y0 < y < y1 for x0, x1, y0, y1 in taken)

    near = scatter(rng, (-10, 600, 22, 700), 62, lambda x, y: free(x, y) and not (x < 24 and 130 < y < 560), 3500)
    near += BASIN_SOUNDINGS
    far = scatter(rng, (LEFT + 20, -60, 24, 700), 128, lambda x, y: free(x, y) and not (-575 < x < 5 and 95 < y < 560) and not (-560 < x < -210 and y > 636), 1200)

    def note(x, y):
        deep = float(sea_floor(x, y))
        whole = int(deep)
        part = f'<tspan dy="3.5">{int(deep * 10) % 10}</tspan>' if deep < 21 else ""
        return f'<text x="{x:.0f}" y="{y + 4:.0f}">{whole}{part}</text>'

    # Where the page is narrow, those furthest to the left are under the words.
    edges = (-math.inf, 115, 215, math.inf)
    bands = "".join(f'<g class="band-{k}">{"".join(note(*p) for p in near if a <= p[0] < b)}</g>'
                    for k, (a, b) in enumerate(zip(edges, edges[1:])))
    return bands, "".join(note(*p) for p in far)


# ---- the land ----------------------------------------------------------------


def coastline():
    """The shore between the works: rocky, so it is drawn with corners."""
    whole, islands = [], []
    for line in contours(coast.xs, coast.ys, coast.values, 0):
        if np.allclose(line[0], line[-1]):
            if lengths(line)[-1] > 9:
                islands.append(evenly(line, 2.6))
        elif lengths(line)[-1] > 300:
            whole.append(line)
    main = max(whole, key=lambda line: lengths(line)[-1])
    if main[0][1] > main[-1][1]:
        main = main[::-1]
    upper = evenly(main[main[:, 1] < 189], 2.6)
    lower = evenly(main[main[:, 1] > 591], 2.6)
    return upper, lower, islands


def cliffs(rng, *shores):
    """Short strokes down the steep parts of the shore."""
    pen = Pen()
    for line in shores:
        line = evenly(line, 2.1)
        steep = rough(line[:, 0] + 40, line[:, 1], 46, 2)
        inland = 1 if np.mean(coast(*offset(line, 7).T)) > 0 else -1
        begin, ahead = offset(line, inland * 1.2), offset(line, inland) - line
        for k in range(1, len(line) - 1):
            long = 6.5 * float(ease(steep[k], -0.12, 0.3)) * rng.uniform(0.6, 1.1)
            if long > 1.2 and TOP < line[k][1] < BOTTOM:
                pen.poly([begin[k], begin[k] + long * ahead[k]], False)
    return pen


def land_outline(upper, lower, islands):
    pen = Pen().poly([*upper, (QUAY, 190), (QUAY, 590), *lower, (1360, 750), (1360, -30)])
    for island in islands:
        pen.poly(island)
    return pen


def shades():
    """The light from the north-west in a few steps, darker and lighter than the land."""
    gx, gy = np.gradient(hills.values, hills.step)[::-1]
    lit = -(gx + gy * 1.15) / np.sqrt(1 + 4 * (gx**2 + gy**2))
    kernel = np.exp(-(np.arange(-3, 4) ** 2) / 4.5)
    kernel /= kernel.sum()
    for axis in (0, 1):
        lit = np.apply_along_axis(lambda row: np.convolve(np.pad(row, 3, "edge"), kernel, "valid"), axis, lit)
    out = []
    for name, sign, level in (("dusk", 1, 0.1), ("dusk", 1, 0.24), ("dusk", 1, 0.38), ("glow", -1, 0.1), ("glow", -1, 0.26)):
        pen = Pen()
        for line in areas(hills.xs, hills.ys, sign * lit, level):
            if lengths(line)[-1] > 90:
                pen.spline(economical(line, 1.6, 8, 36), closed=True)
        out.append(f'<path class="{name}" d="{pen}"/>')
    return "".join(out)


# Names on land and in the harbour: the line each is written on.
NAMES = {
    "skansin": [(647, 146), (664, 151), (682, 149), (700, 141)],
    "tinganes": [(678, 692), (695, 697), (715, 698), (737, 694)],
    "fjord": [(-530, 676), (-440, 664), (-340, 662), (-240, 668)],
}


HEIGHT_LABELS = (
    (25, (742, 60)), (50, (905, 120)), (50, (880, 668)), (75, (1010, 60)), (75, (1060, 690)), (100, (1160, 240)), (150, (1262, 320)),
)


def height_lines(town):
    """Height contours every 5 m, higher up fewer. The bold ones have numbers."""
    fine, index, labels = Pen(), Pen(), []
    marks = []
    for level, near in HEIGHT_LABELS:
        at, label = label_on(hills, level, near, town.vacant)
        marks.append((level, at))
        labels.append(label)
    written = [p for name in ("skansin", "tinganes") for p in through(NAMES[name], 9) + (2, -3)]
    for level in [*range(5, 100, 5), *np.arange(100, 300, 12.5)]:
        pen = index if level % 25 == 0 else fine
        draw_contours(pen, hills, level, error=1.2, holes=[at for mark, at in marks if mark == level] + written)
    return fine, index, "".join(labels)


# ---- the town ------------------------------------------------------------------

# Streets: how wide, and through which places. Main roads first.
STREETS = (
    (5.4, [(676, -30), (698, 30), (718, 84), (716, 140), (706, 196), (703, 244), (703, 289)]),
    (5.4, [(703, 491), (704, 530), (712, 576), (736, 612), (752, 660), (758, 750)]),
    (5.4, [(806, -30), (824, 46), (820, 126), (812, 184), (809, 240), (808, 290), (808, 392), (808, 490), (814, 556), (834, 620), (846, 690), (850, 750)]),
    (5.4, [(808, 390), (880, 384), (960, 398), (1040, 432), (1130, 442), (1230, 412), (1350, 398)]),
    (3.4, [(APRON, 290), (808, 290), (880, 293), (960, 302), (1030, 320)]),
    (3.4, [(APRON, 490), (808, 490), (880, 496), (950, 508), (1022, 530)]),
    (3.4, [(705, 240), (758, 236), (809, 233), (880, 226), (950, 234), (1012, 254), (1030, 320), (1046, 374), (1040, 432), (1030, 480), (1022, 530)]),
    (3.4, [(707, 190), (760, 184), (812, 180), (888, 172), (960, 184), (1012, 254)]),
    (3.4, [(717, 126), (770, 124), (820, 122), (880, 112), (944, 122), (960, 184)]),
    (3.4, [(824, 50), (884, 56), (880, 112), (888, 172), (880, 226), (880, 293), (880, 384), (880, 440), (880, 496), (884, 548), (880, 580), (896, 630)]),
    (3.4, [(960, 184), (950, 234), (960, 302), (962, 350), (960, 398), (956, 452), (950, 508), (946, 552)]),
    (3.4, [(808, 340), (880, 339), (962, 350), (1046, 374)]),
    (3.4, [(808, 441), (880, 440), (956, 452), (1030, 480), (1110, 506), (1130, 442)]),
    (3.4, [(836, 624), (896, 630), (966, 646), (1030, 622), (1096, 606), (1130, 530), (1110, 506)]),
    (2.6, [(758, 184), (758, 236), (757, 290)]),
    (2.6, [(757, 490), (758, 530), (712, 540)]),
    (2.6, [(896, 630), (910, 684), (900, 750)]),
    (2.6, [(966, 646), (974, 700), (1030, 716), (1090, 690), (1096, 606)]),
    (2.6, [(1030, 320), (1086, 296), (1128, 254), (1098, 222), (1130, 178), (1196, 196), (1190, 132), (1250, 104), (1350, 96)]),
    (2.6, [(1130, 442), (1150, 380), (1210, 346), (1230, 412)]),
    (2.6, [(944, 122), (984, 70), (960, 22), (970, -30)]),
    (2.6, [(884, 56), (960, 22)]),
    (2.2, [(718, 84), (744, 70), (752, 30), (738, -30)]),
    (2.2, [(752, 30), (790, 24), (816, 4)]),
    (1.9, [(736, 612), (718, 630), (712, 662), (722, 692), (756, 692)]),
    (1.9, [(718, 630), (698, 642), (712, 662)]),
    (1.9, [(712, 662), (690, 668), (666, 669), (646, 668)]),
)
PATHS = (  # on foot
    [(1190, 132), (1230, 170), (1280, 180), (1300, 224), (1350, 250)],
    [(910, 684), (960, 740)],
    [(984, 70), (1040, 40), (1100, 60), (1190, 132)],
    [(757, 532), (780, 548), (810, 540)],
    [(764, 494), (782, 514), (780, 548)],
)
CIVIC = (  # the town's own buildings: outline, and a courtyard if there is one
    ([(712, 195.5), (752, 191.5), (753, 232), (711, 234)], [(721.5, 204.5), (743, 202.5), (743.5, 222), (721, 223.5)]),
    ([(818, 346), (872, 345), (872, 378), (818, 379)], [(828, 355), (862, 354.5), (862, 369), (828, 369.5)]),
    ([(894, 190), (922, 189), (922, 199), (938, 199), (938, 209), (922, 209), (922, 222), (910, 222), (910, 205), (894, 205)], []),
    ([(856, 648), (873, 646), (874, 654), (887, 655), (886, 685), (875, 684), (876, 666), (867, 665), (866, 673), (855, 672)], []),
    ([(984, 330), (1022, 334), (1018, 362), (980, 358)], []),
    ([(716, 498), (748, 498), (748, 514), (736, 514), (736, 522), (716, 522)], []),
)
SQUARE = [(APRON, 293), (804, 293), (804, 487), (APRON, 487)]
PARK = np.array([(762, 495), (803, 495), (808, 552), (806, 566), (772, 563), (764, 545)])
GREENS = (
    PARK,
    np.array([(818, 562), (876, 552), (874, 498), (820, 496)]),
    np.array([(886, 566), (940, 580), (940, 556), (888, 550)]),
)
PITCH = (793, 654, 0.12, 0.66)  # the football pitch: its middle, how it is turned, and its size
CHURCH = (783, 262)
FORT = (668, 96)


def shaded_half(box):
    """The side of a gabled roof that is turned away from the light in the north-west."""
    cx, cy, hw, hh, angle = box
    if hw < hh:
        hw, hh, angle = hh, hw, angle + math.pi / 2
    if math.cos(angle) * 0.8 - math.sin(angle) * 0.6 < 0:
        hh = -hh
    return turned([(-hw, 0), (hw, 0), (hw, hh), (-hw, hh)], angle, (cx, cy))


def courtyard_slopes(outline, yard):
    """The same for a building around a yard, whose ridge runs all the way round."""
    ridge = [((a + c) / 2, (b + d) / 2) for (a, b), (c, d) in zip(outline, yard)]
    out = []
    for i in range(len(outline)):
        j = (i + 1) % len(outline)
        ahead = np.subtract(outline[j], outline[i])
        shaded = outline if ahead[1] * 0.6 - ahead[0] * 0.8 > 0 else yard
        out.append([ridge[i], ridge[j], shaded[j], shaded[i]])
    return out


class Town:
    """Puts houses along the streets, wherever there is room for them."""

    def __init__(self, rng):
        self.rng = rng
        self.streets = [(wide, through(points, 7)) for wide, points in STREETS]
        self.room = Raster(self._room, 640, RIGHT + 30, TOP - 30, BOTTOM + 30, 3)
        self.shapes = []  # outlines, each with the number of its tone
        self.slopes = []  # halves of roofs that lie in the shade
        self.boxes = []  # what is taken, as rectangles: middle, half sizes, angle
        for outline, _ in CIVIC:
            (x0, y0), (x1, y1) = np.min(outline, 0), np.max(outline, 0)
            self.boxes.append(((x0 + x1) / 2, (y0 + y1) / 2, (x1 - x0) / 2, (y1 - y0) / 2, 0))

    def _room(self, x, y):
        free = shore(x, y) - 7
        for wide, line in self.streets:
            free = np.minimum(free, distance(x, y, line) - wide / 2)
        free = np.minimum(free, distance(x, y, STREAM) - 5)
        for shape in (SQUARE, *GREENS, pitch_corners(6)):
            shape = np.asarray(shape)
            free = np.where(inside(x, y, shape), -5, free)
        free = np.where((x < APRON + 4) & (y > 180) & (y < 598), -5, free)
        for name in ("skansin", "tinganes"):
            free = np.minimum(free, distance(x, y, np.array(NAMES[name]) + (3, -3)) - 8)
        free = np.minimum(free, np.hypot(x - FORT[0], y - FORT[1]) - 36)
        free = np.minimum(free, np.maximum(np.abs(x - CHURCH[0]) - 21, np.abs(y - CHURCH[1]) - 19))
        return free

    def fits(self, boxes, setback, gap):
        for cx, cy, hw, hh, angle in boxes:
            rim = turned([(sx * hw, sy * hh) for sx in (-1, 0, 1) for sy in (-1, 0, 1)], angle, (cx, cy))
            if min(self.room(*np.array(rim).T)) < setback:
                return False
        return not any(self._touch(a, b, gap) for a in boxes for b in self.boxes)

    @staticmethod
    def _touch(a, b, gap):
        dx, dy = b[0] - a[0], b[1] - a[1]
        if math.hypot(dx, dy) > math.hypot(a[2], a[3]) + math.hypot(b[2], b[3]) + gap:
            return False
        for angle in (a[4], a[4] + math.pi / 2, b[4], b[4] + math.pi / 2):
            ux, uy = math.cos(angle), math.sin(angle)
            reach = gap
            for box in (a, b):
                c, s = math.cos(box[4]), math.sin(box[4])
                reach += box[2] * abs(ux * c + uy * s) + box[3] * abs(uy * c - ux * s)
            if abs(dx * ux + dy * uy) >= reach:
                return False
        return True

    def vacant(self, x, y, gap=8):
        return self.room(x, y) > gap and all(math.dist((x, y), b[:2]) > math.hypot(*b[2:4]) + gap - 1 for b in self.boxes)

    def build(self, kind, w, d, at, angle, setback=1, gap=1):
        """Tries to put one house down. `w` is along the street, `d` away from it."""
        rng = self.rng
        hw, hd = w / 2, d / 2
        if kind == "L":
            a, b = rng.uniform(0.4, 0.55) * w, rng.uniform(0.42, 0.55) * d
            outline = [(-hw, -hd), (hw, -hd), (hw, -hd + b), (-hw + a, -hd + b), (-hw + a, hd), (-hw, hd)]
            parts = [(0, -hd + b / 2, hw, b / 2), (-hw + a / 2, 0, a / 2, hd)]
            if rng.random() < 0.5:
                outline = [(-x, y) for x, y in outline]
                parts = [(-x, y, p, q) for x, y, p, q in parts]
        elif kind == "U":
            a, b = 0.27 * w, 0.42 * d
            outline = [(-hw, -hd), (hw, -hd), (hw, hd), (hw - a, hd), (hw - a, -hd + b), (-hw + a, -hd + b), (-hw + a, hd), (-hw, hd)]
            parts = [(0, -hd + b / 2, hw, b / 2), (-hw + a / 2, 0, a / 2, hd), (hw - a / 2, 0, a / 2, hd)]
        elif kind == "T":
            a, b = 0.36 * w, 0.52 * d
            outline = [(-hw, -hd), (hw, -hd), (hw, -hd + b), (a / 2, -hd + b), (a / 2, hd), (-a / 2, hd), (-a / 2, -hd + b), (-hw, -hd + b)]
            parts = [(0, -hd + b / 2, hw, b / 2), (0, 0, a / 2, hd)]
        else:
            outline = [(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)]
            parts = [(0, 0, hw, hd)]
        boxes = [(*turned([(x, y)], angle, at)[0], p, q, angle) for x, y, p, q in parts]
        if not self.fits(boxes, setback, gap):
            return False
        self.boxes += boxes
        self.shapes.append((turned(outline, angle, at), rng.random() < 0.36))
        self.slopes += [shaded_half(box) for box in boxes if box[2] * box[3] > 13]
        return True

    def settle(self):
        rng = self.rng
        for wide, line in self.streets:
            along = lengths(line)
            for side in (-1, 1):
                at = rng.uniform(2, 6)
                while at < along[-1] - 4:
                    x = np.interp(at, along, line[:, 0])
                    y = np.interp(at, along, line[:, 1])
                    centre = float(bump(x, y, 780, 390, 190, 270))
                    old = x < 760 and y > 600
                    far = max(0, (x - 1000) / 330)
                    if rng.random() < far * 0.8 or not (TOP - 25 < y < BOTTOM + 25):
                        at += 14
                        continue
                    if old:
                        w, d, gap, setback = rng.uniform(6, 9), rng.uniform(5, 7), 1.2, 0.8
                        kind = rng.choice("RRRL")
                    elif centre > 0.42:
                        w, d, gap, setback = rng.uniform(9, 17), rng.uniform(9, 13), rng.choice((0, 0, 0, 1.6)), 1.3
                        kind = rng.choice("RRRRLLT")
                        if rng.random() < 0.14:
                            w, d, kind, gap = rng.uniform(20, 27), rng.uniform(15, 19), "U", 1.5
                    elif centre > 0.12:
                        w, d, gap, setback = rng.uniform(7, 11), rng.uniform(6.5, 9), rng.choice((0, 0, 1.6, 3)), rng.uniform(1.3, 2)
                        kind = rng.choice("RRRRRL")
                    else:
                        w, d, gap, setback = rng.uniform(7, 10.5), rng.uniform(6, 8), rng.uniform(5, 13), rng.uniform(2, 4)
                        kind = rng.choice("RRRRLLT")
                        if kind != "R":
                            w, d = w * 1.25, d * 1.3
                    middle = at + w / 2
                    if middle > along[-1]:
                        break
                    x = np.interp(middle, along, line[:, 0])
                    y = np.interp(middle, along, line[:, 1])
                    ax, bx = np.interp([middle - 3, middle + 3], along, line[:, 0])
                    ay, by = np.interp([middle - 3, middle + 3], along, line[:, 1])
                    angle = math.atan2(by - ay, bx - ax) + (math.pi if side < 0 else 0)
                    away = wide / 2 + setback + d / 2 + 0.2
                    spot = (x - math.sin(angle) * away, y + math.cos(angle) * away)
                    done = self.build(kind, w, d, spot, angle, setback - 0.3, gap - 0.05 if gap else -0.15)
                    at += w + gap if done else 2.5
        # Sheds and back houses in the yards.
        for x, y in scatter(rng, (700, 1040, 10, 710), 11, lambda x, y: float(self.room(x, y)) > 14, 1500):
            angle = self._along(x, y)
            self.build("R", rng.uniform(5, 9), rng.uniform(4, 6), (x, y), angle, 3, 2.4)

    def _along(self, x, y):
        best = min((line for _, line in self.streets), key=lambda line: np.min(np.hypot(line[:, 0] - x, line[:, 1] - y)))
        i = int(np.argmin(np.hypot(best[:, 0] - x, best[:, 1] - y)))
        a, b = best[max(0, i - 1)], best[min(len(best) - 1, i + 1)]
        return math.atan2(b[1] - a[1], b[0] - a[0])

    def houses(self):
        """The outlines in two tones, the town's own buildings, and all shaded roofs."""
        tones, civic, slopes = (Pen(), Pen()), Pen(), Pen()

        def by_place(shape):
            return round(shape[0][1] / 40), shape[0][0]

        def seen(shape):
            return in_view(np.array(shape)).any()

        for outline, yard in CIVIC:
            civic.poly(outline)
            if yard:
                civic.poly(yard[::-1])
                for slope in courtyard_slopes(outline, yard):
                    slopes.poly(slope)
        for shape, tone in sorted(self.shapes, key=lambda house: by_place(house[0])):
            if seen(shape):
                tones[tone].poly(shape)
        for slope in sorted(filter(seen, self.slopes), key=by_place):
            slopes.poly(slope)
        return tones, civic, slopes

    def roads(self):
        out = {}
        for wide, line in self.streets:
            out.setdefault(wide, Pen()).spline(economical(line, 0.15, 5, 30))
        return "".join(f'<path stroke-width="{wide}" d="{pen}"/>' for wide, pen in out.items())


def pitch_corners(more=0):
    x, y, angle, size = PITCH
    w, h = 21 * size + more, 33 * size + more
    return turned([(-w, -h), (w, -h), (w, h), (-w, h)], angle, (x, y))


def pitch():
    x, y, angle, size = PITCH
    lines = ("M-21-33h42v66h-42zM-21 0h42M-10-33v9h20v-9M-10 33v-9h20v9M-4.6-33v3.4h9.2v-3.4M-4.6 33v-3.4h9.2v3.4"
             "M-6.5 0a6.5 6.5 0 1 0 13 0 6.5 6.5 0 1 0-13 0")
    return (f'<g class="pitch" transform="translate({x} {y})rotate({math.degrees(angle):.1f})scale({size})">'
            f'<path class="turf" d="M-25-37h50v74h-50z"/><path class="mown" d="M-21-33h42v11h-42zM-21-11h42V0h-42zM-21 11h42v11h-42z"/>'
            f'<path class="chalk" d="{lines}"/></g>')


def church():
    x, y = CHURCH
    return (f'<g class="church" transform="translate({x} {y})rotate(-2)">'
            '<path class="yard" d="M-19-17h38v33h-38z"/>'
            '<path class="cast" transform="translate(1.6 1.8)" d="M-15-5H1v-6h8v6h5q4 1 4 5t-4 5H9v6H1V5h-16z"/>'
            '<path class="roof" d="M-15-5H1v-6h8v6h5q4 1 4 5t-4 5H9v6H1V5h-16z"/>'
            '<path class="ridge" d="M-15 0H16M5-11V11M-15-5h7V5h-7M-15-5l7 10M-8-5l-7 10"/></g>')


def fort():
    """Skansin: earthworks with four corners, the old light and its guns."""
    x, y = FORT
    outer = []
    for k in range(4):
        a = math.pi / 4 + k * math.pi / 2
        for r, turn in ((15, -0.42), (22, -0.2), (24, 0), (22, 0.2), (15, 0.42)):
            outer.append((r * math.cos(a + turn), r * math.sin(a + turn)))
    inner = [(p * 0.7, q * 0.7) for p, q in outer]
    rays = Pen()
    ring = evenly(np.array(outer + outer[:1]), 3)[:-1]
    for p, q in ring:
        rays.move((p, q)).line((p * 1.17, q * 1.17))
    return (f'<g class="fort" transform="translate({x} {y})rotate(12)"><path class="ray" d="{rays}"/>'
            f'<path class="wall" d="{Pen().poly(outer)}{Pen().poly(inner[::-1])}"/>'
            '<path class="roof" d="M-7-5h9v4h-9zM3 3h5v4H3zM-8 4h6v3h-6z"/>'
            '<circle class="roof" cx="6" cy="-4" r="2.6"/><path class="gun" d="M-13-9l-4-3M-14-5l-5-1.5M-9-13l-3-4"/></g>')


def trees(rng, town):
    """Crowns in the parks, on the square and in the woods: large, middling and small ones."""
    pens = Pen(), Pen(), Pen()
    crowns = []
    ways = [through(p, 5) for p in PATHS[3:]]
    lawn = Raster(lambda x, y: np.minimum(distance(x, y, STREAM) - 7, np.min([distance(x, y, w) for w in ways], 0) - 4), 750, 950, 490, 590, 2)
    clumps = Raster(lambda x, y: rough(x + 60, y, 26, 2), 750, 950, 490, 590, 2)
    for shape in GREENS:
        (x0, y0), (x1, y1) = shape.min(0), shape.max(0)
        crowns += scatter(rng, (x0, x1, y0, y1), 4.4, lambda x, y: lawn(x, y) > 0 and clumps(x, y) > -0.04 and inside(np.array(x), np.array(y), shape), 900)
    # Two on each side of the square and then a gap for a street lamp.
    crowns += [(x + rng.uniform(-0.8, 0.8), y + rng.uniform(-0.6, 0.6)) for y in (299, 481) for k, x in enumerate(range(712, 803, 7)) if k % 3 < 2]
    for p in sorted(crowns):
        pens[rng.random() < 0.45].dot(p)
    grown = Raster(lambda x, y: rough(x, y, 70, 2) + 0.5 * bump(x, y, 762, 60, 30, 44) + 0.5 * bump(x, y, 1130, 120, 110, 60)
                   + 0.45 * bump(x, y, 940, 690, 60, 40), 690, RIGHT + 10, TOP, BOTTOM, 8)

    def woods(x, y):
        return grown(x, y) > 0.34 and town.room(x, y) > 5 and all(math.dist((x, y), b[:2]) > max(b[2:4]) + 5 for b in town.boxes)

    for p in sorted(scatter(rng, (700, RIGHT, 0, 720), 6.4, woods, 5200)):
        pens[2].dot(p)
    return pens


# ---- the harbour works -----------------------------------------------------------


def clip(shape, normal, reach):
    """What of a convex shape lies on the near side of a line."""
    out = []
    for a, b in zip(shape, shape[1:] + shape[:1]):
        da = a[0] * normal[0] + a[1] * normal[1] - reach
        db = b[0] * normal[0] + b[1] * normal[1] - reach
        if da <= 0:
            out.append(a)
        if da * db < 0:
            t = da / (da - db)
            out.append((a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])))
    return out


def stones(rng, axis, seaward):
    """The armour of a breakwater: blocks that lie against each other, the largest towards the sea.

    The blocks in three tones, the edges of them that catch the light, and the
    shape of the whole heap, whose colour is seen in the gaps.
    """
    along = lengths(axis)
    seeds = []  # where a block lies, its size, and which way its slope faces
    for away, size, keep in ((8.8, 3.6, 1), (13.2, 4.1, 1), (18, 4.7, 1), (22.6, 4.6, 0.45), (-8.7, 3.4, 1), (-12.6, 3.5, 0.85)):
        at = rng.uniform(0, 3)
        while at < along[-1] - 2:
            i = min(max(np.searchsorted(along, at), 1), len(axis) - 1)
            ahead = (axis[i] - axis[i - 1]) / max(np.hypot(*(axis[i] - axis[i - 1])), 1e-9)
            facing = math.copysign(1, away) * seaward * np.array([-ahead[1], ahead[0]])
            x, y = axis[i] + (abs(away) + rng.uniform(-0.9, 0.9)) * facing
            if x < QUAY - 1 and rng.random() < keep:
                seeds.append((float(x), float(y), size * rng.uniform(0.8, 1.15), facing))
            at += size * rng.uniform(1.15, 1.7)
    head = axis[-1]
    back = math.atan2(*(axis[-8] - head)[::-1])
    for radius, size, keep in ((15, 3.8, 1), (19.8, 4.4, 1), (24.4, 4.6, 0.5)):
        count = round(2 * math.pi * radius / (1.4 * size))
        for k in range(count):
            a = back + 2 * math.pi * (k + rng.uniform(-0.2, 0.2)) / count
            if abs((a - back + math.pi) % (2 * math.pi) - math.pi) > 1.0 and rng.random() < keep:
                facing = np.array([math.cos(a), math.sin(a)])
                seeds.append((*(head + radius * facing), size * rng.uniform(0.85, 1.1), facing))
    tones, edges = (Pen(), Pen(), Pen()), Pen()
    for k, (x, y, size, facing) in enumerate(seeds):
        spin = rng.uniform(0, 1)
        cell = [(size * rng.uniform(0.8, 1.15) * math.cos(spin + a * math.pi / 3), size * math.sin(spin + a * math.pi / 3)) for a in range(6)]
        for j, (u, v, other, _) in enumerate(seeds):
            gap = math.dist((x, y), (u, v))
            if j != k and 0 < gap < 12:
                cell = clip(cell, ((u - x) / gap, (v - y) / gap), gap * size / (size + other) - 0.32)
        cell = [p for i, p in enumerate(cell) if math.dist(p, cell[i - 1]) > 1.2]
        if len(cell) < 3:
            continue
        lit = float(np.dot(facing, LIGHT_FROM)) * 0.55 + rng.uniform(-0.6, 0.6)
        tones[0 if lit < -0.25 else 1 if lit < 0.3 else 2].poly([(x + p, y + q) for p, q in cell])
        # The side towards the light, as one line.
        bright = [np.dot((q[1] - p[1], p[0] - q[0]), LIGHT_FROM) > 0.35 * math.dist(p, q) for p, q in zip(cell, cell[1:] + cell[:1])]
        if any(bright) and not all(bright):
            first = next(i for i in range(len(cell)) if bright[i] and not bright[i - 1])
            line = [cell[first]]
            while bright[first % len(cell)] and len(line) <= len(cell):
                first += 1
                line.append(cell[first % len(cell)])
            edges.poly([(x + 0.86 * p, y + 0.86 * q) for p, q in line], False)
    spots = np.array([seed[:3] for seed in seeds])

    def heap(x, y):
        return np.max(spots[:, 2] + 0.9 - np.hypot(x[..., None] - spots[:, 0], y[..., None] - spots[:, 1]), -1)

    (x0, y0), (x1, y1) = spots[:, :2].min(0) - 12, spots[:, :2].max(0) + 12
    xs, ys, x, y = grid(x0, x1, y0, y1, 2)
    mass = Pen()
    for line in areas(xs, ys, heap(x, y), 0):
        if lengths(line)[-1] > 60:
            mass.poly(economical(line, 0.25, 2.5, 9))
    return mass, tones, edges


LIGHT_FROM = (-0.6, -0.8)  # north-west, for everything that stands on this chart


def breakwater(rng, axis):
    middle = np.array((520, 390))
    ahead = axis[40] - axis[30]
    side = np.array([-ahead[1], ahead[0]])
    seaward = 1 if np.dot(side, axis[35] - middle) > 0 else -1
    mass, tones, edges = stones(rng, axis, seaward)
    line = evenly(axis, 15)  # built of straight pieces
    crown = [*offset(line, 6.4), *offset(line, -6.4)[::-1]]
    joints = Pen()
    for p, q in list(zip(offset(line, 6.4), offset(line, -6.4)))[1:-1]:
        joints.poly([p, q], closed=False)
    hx, hy = axis[-1]
    wall = Pen().poly(offset(line, 5.1 * seaward)[:-1], closed=False)
    kerb = Pen().poly(offset(line, -5.2 * seaward)[:-1], closed=False)
    lamps = Pen()
    for p in offset(evenly(axis, 30), -3.6 * seaward)[1:-1]:
        lamps.dot(p)
    blocks = "".join(f'<path class="rock tone-{k}" d="{pen}"/>' for k, pen in enumerate(tones))
    return (f'<path class="heap" d="{mass}"/>{blocks}<path class="rock-edge" d="{edges}"/>'
            f'<path class="slab" d="{Pen().poly(crown)}"/><circle class="slab" cx="{hx:g}" cy="{hy:g}" r="12.4"/>'
            f'<path class="joint" d="{joints}"/><path class="parapet" d="{wall}"/><path class="kerb" d="{kerb}"/>'
            f'<path class="post" d="{lamps}"/>')


PIERS = ((250, 520), (390, 470), (530, 520))  # where across, and where each begins


def piers():
    decks, joints, rails, fenders, posts = Pen(), Pen(), Pen(), Pen(), Pen()
    for y, x in PIERS:
        decks.poly([(QUAY + 2, y - 7), (x + 16, y - 7), (x + 13, y - 9.5), (x + 3, y - 9.5), (x, y - 6.5),
                    (x, y + 6.5), (x + 3, y + 9.5), (x + 13, y + 9.5), (x + 16, y + 7), (QUAY + 2, y + 7)])
        for at in range(x + 26, QUAY, 12):
            joints.poly([(at, y - 7), (at, y + 7)], closed=False)
        for dy in (-3.6, 3.6):
            rails.poly([(x + 18, y + dy), (QUAY + 9, y + dy)], closed=False)
        for at in range(x + 22, QUAY - 2, 12):
            for side in (-1, 1):
                fenders.dot((at, y + side * 7.9))
                posts.dot((at + 6, y + side * 5.6))
        for dx, dy in ((4, -6), (4, 6), (10, -6.5), (10, 6.5)):
            posts.dot((x + dx, y + dy))
    return (f'<path class="cast" transform="translate(2.2 2.6)" d="{decks}"/><path class="fender" d="{fenders}"/>'
            f'<path class="slab" d="{decks}"/><path class="joint" d="{joints}"/><path class="rail" d="{rails}"/>'
            f'<path class="post" d="{posts}"/>')


def oblong(x, y, w, h):
    return [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]


TRACKS = (QUAY + 9, QUAY + 13)  # the railway along the quay


def quay(rng):
    """The wall at the water, its bollards, the rails, and what stands on the quay."""
    fenders, posts = Pen(), Pen()
    for y in range(213, 570, 14):
        if min(abs(y - p) for p, _ in PIERS) > 10:
            fenders.dot((QUAY - 0.9, y))
            posts.dot((QUAY + 4, y + 7))
    cope = Pen().poly([(QUAY + 2.6, 208), (QUAY + 2.6, 572)], False).poly([(QUAY, 190), (QUAY, 590)], False)
    rails = Pen()
    for x in TRACKS:
        rails.poly([(x, 204), (x, 576)], False)
    roof, dark, ridge = Pen(), Pen(), Pen()
    for x, y, w, h in ((660, 262, 32, 22), (660, 498, 32, 26), (660, 534, 32, 40)):
        roof.poly(oblong(x, y, w, h))
        dark.poly(oblong(x, y + h / 2, w, h / 2))
        ridge.poly([(x, y + h / 2), (x + w, y + h / 2)], False)
        for k in range(1, 5):
            at = x + w * k / 5
            ridge.poly([(at, y + 2.5), (at, y + h / 2 - 2)], False).poly([(at, y + h / 2 + 2), (at, y + h - 2.5)], False)
    joints = Pen()
    for y in range(208, 576, 23):
        joints.poly([(QUAY + 2.6, y), (APRON, y)], False)
    lorries = "".join(f'<use href="#lorry" transform="translate({x} {y})rotate({turn})"/>'
                      for x, y, turn in ((664, 367, 90), (664, 413, 90), (672, 390, -90)))
    # Boxes that wait for a ship.
    stacks, ground = [Pen() for _ in CARGO], Pen()
    for x in (660, 676.6):
        ground.poly(oblong(x, 209, 15.6, 49))
        for row in range(10):
            if rng.random() < 0.86:
                kind = rng.choices(range(len(CARGO)), CARGO_SHARE)[0]
                stacks[kind].poly(oblong(x, 209 + row * 4.7 + (2 if row > 4 else 0), 15.6, 4.2))
    boxes = "".join(f'<path class="{name}" d="{pen}"/>' for name, pen in zip(CARGO, stacks) if str(pen))
    return (f'<path class="apron" d="M{QUAY} 190H{APRON - 14}q14 0 14 14V576q0 14-14 14H{QUAY}z"/><path class="joint" d="{joints}"/><path class="rail" d="{rails}"/><path class="fender" d="{fenders}"/>'
            f'<path class="cope" d="{cope}"/><path class="post" d="{posts}"/>'
            f'<path class="cast" transform="translate(2 2.4)" d="{roof}{ground}"/><path class="hall" d="{roof}"/><path class="slope" d="{dark}"/>'
            f'<path class="ridge" d="{ridge}"/><g class="stacks">{boxes}</g>{lorries}')


BOATS = (
    '<g id="yacht"><path class="keel" d="M8 0C4-2.6 0-2.7-7-2.1V2.1C0 2.7 4 2.6 8 0z"/>'
    '<path class="well" d="M-6-1.2h4.5v2.4H-6z"/><path class="spar" d="M3 0H-6M.5-2.4v4.8"/></g>'
    '<g id="lorry"><path class="shade" d="M-11-1.4h21v5.4h-21z"/><path class="navy" d="M-12-2.4h15v4.8h-15z"/><path class="white" d="M4-2.3h4.5q1.5 0 1.5 1.5v1.6q0 1.5-1.5 1.5H4z"/><path class="pane" d="M7-1.7h1.3v3.4H7z"/></g>'
    '<g id="tug"><path class="shade" d="M-12-2.4q0-2 2-2H3C8-4.4 13.5-1 14.5 2.6 13.5 5 8 7.6 3 7.6h-13q-2 0-2-2z"/>'
    '<path class="rubber" d="M-14-3q0-2.2 2.2-2.2H2C8-5.2 13-2.6 13 0S8 5.2 2 5.2h-13.8Q-14 5.2-14 3z"/>'
    '<path class="lifeboat" d="M-12.6-2.7q0-1.2 1.2-1.2H2C7-3.9 11.3-2 11.3 0S7 3.9 2 3.9h-13.4q-1.2 0-1.2-1.2z"/>'
    '<path class="white" d="M-3-3.1h6.5L6-1.6v3.2L3.5 3.1H-3z"/><path class="glass" d="M3.2-2.2L4.9-1.2v2.4L3.2 2.2"/><path class="pipe" d="M-4.6-1.8h0M-4.6 1.8h0"/><path class="gear" d="M-10.2-1.5h2.4v3h-2.4z"/></g>'
    '<g id="launch"><path class="keel" d="M7.5 0C5-2.4 2-2.8-7-2.5V2.5C2 2.8 5 2.4 7.5 0z"/>'
    '<path class="well" d="M-2.5-1.7h4.2L3-1V1L1.7 1.7h-4.2z"/></g>'
)


def boats(rng):
    """Small craft at the outer piers, bows to the pier."""
    out, fingers = [], Pen()
    for y, side in ((250, -1), (530, 1)):
        edge = y + side * 7
        for k in range(12):
            at = 548 + 7.4 * k
            if k % 2 == 0:
                fingers.poly([(at - 3.7, edge), (at - 3.7, edge + side * 15)], False)
            if rng.random() < 0.84:
                kind = rng.choice(("yacht", "yacht", "launch"))
                size = rng.uniform(0.86, 1.12)
                turn = -90 * side + rng.uniform(-2, 2)
                place = f"translate({at:.1f} {edge + side * (1.6 + 8 * size):.1f})rotate({turn:.0f})scale({size:.2f})"
                out.append(f'<use href="#{kind}" transform="{place}"/>')
    out += ['<use href="#tug" transform="translate(566 263.5)rotate(180)"/>', '<use href="#tug" transform="translate(590 516.5)"/>']
    return f'<path class="finger" d="{fingers}"/>' + "".join(out)


CRANES = ((497, 390, -72), (529, 390, 104))


def crane():
    """A harbour crane from above: carriage, turning house, and to the right the lattice boom with its spreader."""
    web = Pen().move((7, -2.1))
    for k in range(1, 18):
        x = 7 + 3 * k
        half = 2.2 - 1.5 * (x - 5) / 55
        web.line((x, half if k % 2 else -half))
    return ('<g id="crane"><path class="foot" d="M-6.5-6.5H-4v13h-2.5zM4-6.5h2.5v13H4z"/><path class="carriage" d="M-5-4.5H5v9H-5z"/>'
            f'<path class="web" d="{web}"/><path class="boom" d="M5-2.2L60-.7V.7L5 2.2"/>'
            '<path class="cabin" d="M-9-3.4h6l1-1.1h6l2 1.5v6l-2 1.5h-6l-1-1.1h-6z"/><path class="weight" d="M-9-3.4h3.2v6.8H-9z"/>'
            '<path class="pane" d="M4 1.2h3v2.4H4z"/><path class="spreader" d="M55.5-2h9v4h-9zM55.5-2l9 4M55.5 2l9-4"/></g>')


# ---- the ships --------------------------------------------------------------------

CARGO = ("navy", "sky", "teal", "snow", "coral")
CARGO_SHARE = (32, 24, 17, 17, 10)
BAYS = (-65.4, -44.4, -23.4)  # where each bay begins
ROWS = 8
BOX, ROW, BAY = 4.3, 4.6, 19.6  # how wide a box is, a row of them, and how long a bay

HULL = ("M-97.5-21.2C-101.6-20.4-104-12-104 0S-101.6 20.4-97.5 21.2C-90 22.6-82 23-70 23H8C38 23 63 14.4 84.6 1.6"
        "Q87 0 84.6-1.6C63-14.4 38-23 8-23H-70C-82-23-90-22.6-97.5-21.2z")
DECK = ("M-96.6-19.6C-100-18.6-102.3-11-102.3 0S-100 18.6-96.6 19.6C-90 21-82 21.4-70 21.4H8C36.8 21.4 60.6 13.2 80.6 1.5"
        "Q82.2 0 80.6-1.5C60.6-13.2 36.8-21.4 8-21.4H-70C-82-21.4-90-21-96.6-19.6z")
BOARD = "M-1-17.4H33L62-8.6V8.6L33 17.4H-1z"  # where the version is painted


def half_beam(x):
    """Half the width of the hull at a place along it."""
    if x < -70:
        return 23 - 5 * max(0, (-70 - x) / 34) ** 2.6
    if x < 8:
        return 23
    curve = bezier(((8, 23), (38, 23), (63, 14.4), (84.6, 1.6)), 80)
    return float(np.interp(x, curve[:, 0], curve[:, 1]))


def cargo(rng):
    """What a ship has on deck: boxes in stacks of different heights."""
    paint = [Pen() for _ in CARGO]
    shadow, low, seams, marks, edges = Pen(2), Pen(), Pen(), Pen(), Pen(2)
    top = -ROWS * ROW / 2 + (ROW - BOX) / 2
    for x in BAYS:
        tiers = [rng.choice((3, 4, 4, 5, 5)) for _ in range(ROWS)]
        for _ in range(rng.choice((0, 1, 1))):
            tiers[rng.randrange(ROWS)] = rng.choice((0, 2))
        kind = rng.choices(range(len(CARGO)), CARGO_SHARE)[0]
        for row, tier in enumerate(tiers):
            y = top + row * ROW
            drop = min(BOX, max(0, (tiers[row - 1] if row else 0) - tier) * 0.75)
            if drop:
                shadow.poly(oblong(x, y - 0.15, BAY, drop))
            if not tier:
                continue
            for begin, long in ((x, 9.6), (x + 10, 9.6)) if rng.random() < 0.24 else ((x, BAY),):
                if rng.random() < 0.62:
                    kind = rng.choices(range(len(CARGO)), CARGO_SHARE)[0]
                paint[kind].poly(oblong(begin, y, long, BOX))
                edges.poly([(begin, y + 0.35), (begin + long, y + 0.35)], False)
                if tier <= 3:
                    low.poly(oblong(begin, y, long, BOX))
                if long > 12 and rng.random() < 0.3:
                    marks.poly(oblong(begin + 2.2, y + 1.4, 5.2, 1.5))
                for end in (begin + 0.9, begin + long - 0.9):
                    seams.poly([(end, y + 0.3), (end, y + BOX - 0.3)], False)
    bays = Pen()
    for x in BAYS:
        bays.poly(oblong(x, -ROWS * ROW / 2, BAY, ROWS * ROW))
    return ('<path class="shade" d="M-65.4 18.4H-3.8v1.7h-61.6z"/>'
            + "".join(f'<path class="{name}" d="{pen}"/>' for name, pen in zip(CARGO, paint) if str(pen))
            + f'<path class="low" d="{low}"/><path class="ribs" style="fill:url(#ribs)" d="{bays}"/><path class="stencil" d="{marks}"/><path class="seam" d="{seams}"/><path class="gleam" d="{edges}"/><path class="low" d="{shadow}"/>')


def hull():
    """A container ship from above, without its cargo."""
    lashing, hatches, bitts = Pen(), Pen(), Pen()
    for x in (*[b - 1.05 for b in BAYS], BAYS[-1] + BAY + 0.35):
        lashing.poly(oblong(x, -19.4, 0.7, 38.8))
    for x in BAYS:
        for y0, y1 in ((-18.4, -6.3), (-6, 6), (6.3, 18.4)):
            hatches.poly(oblong(x, y0, BAY, y1 - y0))
    for x, y in ((-99, 9), (-99, 6.5), (-93, 18.6), (-90.5, 18.6), (70, 6), (68, 7.2), (79, 1), (52, 15.6), (49.5, 16.6)):
        bitts.dot((x, -y)).dot((x, y))
    return f"""<g id="hull"><path class="hull" d="{HULL}"/><path class="plating" d="{DECK}"/><path class="camber" d="M-102.3 0C-102.3 11-100 18.6-96.6 19.6-90 21-82 21.4-70 21.4H8C36.8 21.4 60.6 13.2 80.6 1.5L81 0z"/><path class="railing" d="{DECK}"/>\
<path class="hatch" d="{hatches}"/><path class="lashing" d="{lashing}"/>\
<path class="gear" d="M-101-3.5h2.6v7h-2.6zM-100.5-14.5h2v4h-2zM-100.5 10.5h2v4h-2zM70.6-4.6h3.4v2.6h-3.4zM70.6 2h3.4v2.6h-3.4z"/>\
<path class="chain" d="M74-3.3l6 2.3M74 3.3l6-2.3"/><path class="spray" d="M64.5-10.6L68 0l-3.5 10.6"/><path class="spar" d="M66-3v6M64.6 0h9"/>\
<path class="bitts" d="{bitts}"/>\
<path class="shade" d="M-95-4.6h9v13h-9zM-86-14.8h16v33h-16zM.6-15.4H34.5L63.5-6.6V11L34.5 19.4H.6z"/>\
<path class="white" d="M-97-6.5h9.5v13H-97zM-87.5-16.5h18v33h-18z"/>\
<path class="funnel" d="M-96-4q0-1.5 1.5-1.5h4q1.5 0 1.5 1.5v8q0 1.5-1.5 1.5h-4Q-96 5.5-96 4z"/><path class="band" d="M-96-1.8h7v3.6h-7z"/>\
<path class="pipe" d="M-94.3-3.7h0M-94.3 3.7h0M-90.8-3.7h0M-90.8 3.7h0"/>\
<path class="lifeboat" d="M-85.5-20.9h7.5q2.5 0 2.5 1.8t-2.5 1.8h-7.5Q-87-17.3-87-19.1t1.5-1.8zM-85.5 17.3h7.5q2.5 0 2.5 1.8t-2.5 1.8h-7.5Q-87 20.9-87 19.1t1.5-1.8z"/>\
<path class="shade" d="M-73-22h7.6v45.2H-73z"/><path class="white" d="M-74.5-23.8h6.2v47.6h-6.2z"/><path class="glass" d="M-68.9-22.5v45"/>\
<path class="shade" d="M-83.5-7h11v17.5h-11z"/><path class="white" d="M-84.5-8.5h9.5v17h-9.5z"/>\
<path class="gear" d="M-73.7-22.8h2.2v1.8h-2.2zM-73.7 21h2.2v1.8h-2.2zM-73.6-2.4h2v4.8h-2zM-86.6-9.6h1.6v3.4h-1.6zM-86.6 6.2h1.6v3.4h-1.6z"/>\
<path class="fine" d="M-83.5-21v-1.2M-79-21v-1.2M-83.5 21v1.2M-79 21v1.2M-91.5 9.5h3M-91.5-9.5h3M-94 12v5M-94-12v-5M-85.5-19.1h8.5M-85.5 19.1h8.5M-87.5-11h12.5M-87.5 11h12.5M-87.5-13.8h12.5M-87.5 13.8h12.5M-81.5-11v-5.5M-81.5 11v5.5M-72.5-23.8v47.6M-74.5-16.5h6.2M-74.5 16.5h6.2M-84.5-8.5h9.5v17h-9.5zM-83 0h7M-81.7-2.8v5.6M-79-3.6v7.2"/>\
<path class="dome" d="M-81.8-5.7h0M-81.8 5.7h0M-77.6 5.9h0"/>\
<path class="cleats" d="{BOARD}"/><path class="board" d="{BOARD}"/><path class="coaming" d="M.6-15.8H32.7L60.4-7.4V7.4L32.7 15.8H.6z"/></g>"""


def ship_plan():
    """The same ship on the drawing board, as it is seen while it is built."""
    frames, holds = Pen(), Pen()
    for x in range(-96, 80, 6):
        half = half_beam(x)
        frames.poly([(x, -half), (x, half)], False)
    for x in BAYS:
        holds.poly(oblong(x, -18.4, BAY, 36.8)).poly([(x, -18.4), (x + BAY, 18.4)], False).poly([(x, 18.4), (x + BAY, -18.4)], False)
    return (f'<g id="plan"><path class="sheet" d="{HULL}"/><path class="frames" d="{frames}"/><path class="holds" d="{holds}"/>'
            f'<path class="keelson" d="M-116 0H98M-104-30v60"/><path class="outline" d="{HULL}"/>'
            f'<path class="holds" d="{DECK}M-97-6.5h9.5v13H-97zM-87.5-16.5h18v33h-18zM-74.5-23.8h6.2v47.6h-6.2z"/>'
            f'<path class="outline board" d="{BOARD}"/></g>')


def brush(points, wide):
    """A stroke that swells and thins out again, as an outline."""
    line = evenly(through(points, 4), 14)
    half = wide / 2 * np.sin(math.pi * np.linspace(0, 1, len(line)) ** 0.8)[:, None]
    middle = offset(line, 1) - line
    return np.vstack([line + middle * half, (line - middle * half)[-2:0:-1]])


def wake():
    """The water a ship moves: the wave from the bow, and the track behind the stern."""
    foam = Pen()
    for side in (-1, 1):
        for points, wide in (
            ([(87, 1), (70, 15), (44, 27), (8, 35), (-40, 43)], 1.8),
            ([(40, 31), (0, 41), (-50, 51), (-100, 62)], 1.1),
            ([(-40, 27), (-90, 29), (-140, 37), (-200, 50)], 1.3),
            ([(-106, 15), (-132, 10), (-164, 15), (-206, 12)], 1.8),
            ([(-108, 5), (-140, 2), (-182, 6), (-236, 3)], 1.5),
        ):
            foam.spline(brush([(x, side * y) for x, y in points], wide), closed=True)
    return f'<path id="wake" d="{foam}"/>'


def moorings(berth):
    """The lines that hold a ship in its berth: to the quay ahead, and to the pier between the two."""
    pier = 1 if berth == 0 else -1
    pen = Pen()
    for side in (-1, 1):
        pen.poly([(72, side * 6), (QUAY + 4 - 548, side * 23)], False)
    for begin, end in ((-96, -72), (-90, -44), (40, 66)):
        pen.poly([(begin, pier * (half_beam(begin) - 1)), (end, pier * 62)], False)
    return f'<path class="moorings" d="{pen}"/>'


def ship(berth, version, place):
    return (f'<g class="ship" transform="{place}">{moorings(berth)}<g class="built"><use class="wake" href="#wake"/><use class="cast" href="#shape" x="3" y="3.6"/>'
            f'<use href="#hull"/><use href="#cargo-{berth}"/></g><use class="drawn" href="#plan"/><text x="27.5" y="8.2">{version}</text></g>')


# ---- the signs ----------------------------------------------------------------------


def polar(radius, degrees):
    a = math.radians(degrees)
    return radius * math.sin(a), -radius * math.cos(a)


def rose():
    """The compass rose: true degrees outside, a finer ring inside, sixteen winds."""
    names = "".join(f'<text transform="rotate({d})" y="-63.4">{d:03d}</text>' for d in range(30, 360, 30))
    rings = "".join(f'<circle class="ring" r="{r}"/>' for r in (81.4, 79.6, 50, 41))
    # The degrees are dashes on circles: how far out, how long, one in how many degrees, how wide.
    for r, long, every, wide in ((78.1, 3, 2, 0.4), (76.6, 6, 10, 0.5), (75.6, 8, 30, 1), (48.4, 3.2, 5, 0.7), (47.2, 5.6, 45, 1)):
        rings += (f'<circle class="degrees" r="{r}" pathLength="360" '
                  f'style="stroke-width:{long};stroke-dasharray:{wide} {every - wide:g};stroke-dashoffset:{wide / 2:g}"/>')
    # Each point is folded: one side of it in the light, the other dark.
    winds = ""
    for first, step, long, wide in ((22.5, 45, 35, 6.5), (45, 90, 47, 8.5), (0, 90, 61, 12)):
        light, dark = Pen(), Pen()
        fold = min(step, 90) / 2
        for k in range(360 // step):
            at = first + k * step
            light.poly([polar(long, at), polar(wide, at - fold), (0, 0)])
            dark.poly([polar(long, at), polar(wide, at + fold), (0, 0)])
        winds += f'<path class="pale" d="{light}"/><path class="full" d="{dark}"/>'
    return (f'<g class="rose" transform="translate(130 143)"><circle class="disc" r="81.4"/>{rings}{names}{winds}'
            '<circle class="hub" r="3.4"/><path class="full" d="M0-99C1.5-94.5 4.6-92.5 4.6-89 4.6-86.5 1.5-85.5 0-83-1.5-85.5-4.6-86.5-4.6-89-4.6-92.5-1.5-94.5 0-99z"/></g>')


# The paved way from the visitors to each berth, under the feet of the visitors.
PROMENADE = "".join(f"M752 390C{APRON - 1} 390 {APRON - 1} {y} {QUAY + 6} {y}" for y in BERTHS)


def graticule():
    lines = Pen()
    for x in range(-1000, 640, 240):
        lines.poly([(x, 0), (x, 720)], False)
    for y in (120, 360, 600):
        lines.poly([(-1080, y), (640, y)], False)
    return lines


BEAM = 136


def beam():
    """The light over the sea: thin wedges on top of each other, so that its edges are soft."""
    x, y = NORTH[-1]
    pen = [Pen().poly([(x, y), *((x + BEAM * math.cos(a), y + BEAM * math.sin(a)) for a in np.radians(np.linspace(214 - half, 214 + half, 7)))])
           for half in (3, 6, 9, 12, 15)]
    return '<g class="beam">' + "".join(f'<path style="fill:url(#ray)" d="{p}"/>' for p in pen) + "</g>"


LIGHT = ('<g class="lights"><circle class="flash" style="fill:url(#glow)" cx="374" cy="296" r="15"/><circle class="tower" cx="374" cy="296" r="7.4"/>'
         '<path class="stair" d="M374 289.8v-2.4M380.2 296h2.4M374 302.2v2.4M367.8 296h-2.4"/><circle class="gallery" cx="374" cy="296" r="4.6"/>'
         '<circle class="lantern" cx="374" cy="296" r="2.3"/><circle class="tower" cx="382" cy="492" r="4.6"/><circle class="green-lantern" cx="382" cy="492" r="2.2"/></g>')


def mark(name, x, y, sign):
    """A buoy as charts draw it: from the side, with its sign on top."""
    return (f'<g class="mark" transform="translate({x} {y})"><ellipse class="ripple" cy="8.5" rx="12" ry="3.6"/>'
            f'<path class="{name}" d="M-3.2 0L-1.5-9h3L3.2 0zM{sign}"/><path class="{name}" d="M-7.5 1Q0-2.4 7.5 1L6.4 7.6Q0 10.6-6.4 7.6z"/>'
            '<path class="hoop" d="M-7 3.8Q0 7 7 3.8"/><path class="gleam" d="M-5 1.6l.7 5.6"/></g>')


LIGHTS_NAMES = (
    '<g class="light-names"><text x="407" y="288">Fl(2) 10s</text><text x="321" y="342" text-anchor="end">Fl.R</text><text x="326" y="478" text-anchor="end">Fl.G</text></g>'
)
MARKS = mark("port", 341, 322, "-3.5-9.5v-7h7v7z") + mark("starboard", 347, 462, "-4.4-9.5L0-17.5 4.4-9.5z")


# ---- the sheet ------------------------------------------------------------------------


def sheet():
    upper, lower, islands = coastline()
    land = land_outline(upper, lower, islands)
    shoreline = Pen().poly([*upper, (QUAY, 190)], False).poly([(QUAY, 590), *lower], False)
    for island in islands:
        shoreline.poly(island)
    fine_sea, index_sea, numbers, numbered = sea_lines()
    town = Town(random.Random(SEED + 1))
    town.settle()
    fine_land, index_land, heights = height_lines(town)
    big, middling, small = trees(random.Random(SEED + 2), town)
    # Left, right, top and bottom of the rose, the two places of the route's name, the words below, the entrance and the light.
    taken = [(28, 232, 35, 251), (-90, 100, 440, 640), (110, 350, 360, 500), (20, 396, 584, 712), (300, 392, 256, 500), (196, 300, 156, 250)]
    taken += [(x - 22, x + 22, y - 18, y + 18) for x, y in numbered]
    near, far = soundings(random.Random(SEED + 3), taken)
    streets = town.roads()
    walks = Pen()
    for line in PATHS:
        walks.spline(economical(through(line, 5), 0.2, 6, 24))
    greens = Pen()
    for shape in GREENS:
        greens.poly(shape)
    (pale, slate), civic, slopes = town.houses()
    cargoes = "".join(f'<g id="cargo-{k}">{cargo(random.Random(SEED + 10 + k))}</g>' for k in (0, 1))
    names = "\n".join(f'<path id="on-{name}" d="{Pen().spline(np.array(line))}"/>' for name, line in NAMES.items())
    stream = Pen().spline(economical(STREAM, 0.25, 5, 24))

    return f"""<svg viewBox="{LEFT} {TOP} {RIGHT - LEFT} {BOTTOM - TOP}" preserveAspectRatio="xMidYMid slice" role="img" \
aria-label="A chart of a harbour and its town, seen from above. The ship v41 is at its berth, and visitors walk to it over the square. In a deploy, v42 comes in between the breakwaters and berths beside it.">
<defs>
<path id="way-0" d="{WAYS[0]}"/>
<path id="way-1" d="{WAYS[1]}"/>
<path id="shape" d="{HULL}"/>
<path id="land" d="{land}"/>
<path id="coast" d="{shoreline}"/>
<path id="pale" d="{pale}"/>
<path id="slate" d="{slate}"/>
<path id="civic" d="{civic}"/>
<path id="crowns" d="{big}"/>
<path id="bushes" d="{middling}"/>
{names}
<clipPath id="ashore"><use href="#land"/></clipPath>
<linearGradient id="offing" gradientUnits="userSpaceOnUse" x1="0" x2="300" y1="0" y2="0"><stop class="band-0"/><stop class="band-1" offset=".37"/><stop class="band-2" offset=".7"/><stop offset="1"/></linearGradient>
<radialGradient id="ray" gradientUnits="userSpaceOnUse" cx="374" cy="296" r="{BEAM}"><stop class="bright" offset=".1"/><stop class="spent" offset="1"/></radialGradient>
<marker id="free" markerUnits="userSpaceOnUse" overflow="visible" orient="0"><use class="free" href="#shape" transform="scale(.97)"/></marker>
<radialGradient id="glow"><stop class="bright"/><stop class="spent" offset="1"/></radialGradient>
<pattern id="ribs" width="1.4" height="9" patternUnits="userSpaceOnUse"><path d="M.5 0v9"/></pattern>
<pattern id="paving" x="{APRON}" y="293" width="27" height="19.4" patternUnits="userSpaceOnUse"><path d="M0 0h27M0 9.7h27M0 0v9.7M13.5 9.7v9.7"/></pattern>
{BOATS}
{crane()}
{hull()}
{ship_plan()}
{cargoes}
{wake()}
</defs>
<g class="sea">{sea_tints()}{beam()}</g>
<path class="graticule" d="{graticule()}"/>
<path class="fathom" style="stroke:url(#offing)" d="{fine_sea}"/><path class="fathom index" style="stroke:url(#offing)" d="{index_sea}"/>
<g class="deep">{numbers}</g>
<g class="soundings">{near}</g><g class="soundings far">{far}</g>
<use class="strand" href="#coast"/><use class="ground" href="#land"/>
<g clip-path="url(#ashore)">
<g class="relief">{shades()}</g>
<path class="green" d="{greens}"/>
<path class="level" d="{fine_land}"/><path class="level index" d="{index_land}"/>
<path class="stream" d="{stream}"/>
<path class="walk" d="{walks}"/>
<g class="streets">{streets}</g>
<path class="square" d="{Pen().poly(SQUARE)}"/><path class="paving" style="fill:url(#paving)" d="{Pen().poly(SQUARE)}"/><path class="promenade" d="{PROMENADE}"/>
<path class="wood" d="{small}"/>
<use class="cast" href="#pale" x="1.5" y="2"/><use class="cast" href="#slate" x="1.5" y="2"/><use class="cast" href="#civic" x="2" y="2.6"/>
<use class="house" href="#pale"/><use class="house slate" href="#slate"/><use class="civic" href="#civic"/><path class="slope" d="{slopes}"/>
<use class="crowns cast" href="#crowns" x="1" y="1.3"/><use class="crowns" href="#crowns"/><use class="crowns small" href="#bushes"/>
{pitch()}{church()}{fort()}
</g>
<use class="shoreline" href="#coast"/><path class="cliff" d="{cliffs(random.Random(SEED + 8), upper, lower)}"/>
<g class="heights">{heights}</g>
<g class="works">{breakwater(random.Random(SEED + 5), north_axis)}{breakwater(random.Random(SEED + 6), south_axis)}{quay(random.Random(SEED + 4))}{piers()}
<g class="boats">{boats(random.Random(SEED + 7))}</g></g>
<g class="names"><text><textPath href="#on-skansin">Skansin</textPath></text><text><textPath href="#on-tinganes">Tinganes</textPath></text></g>
<text class="waters"><textPath href="#on-fjord">Nólsoyarfjørður</textPath></text>
{rose()}
<use class="leading" href="#way-1" id="leading" marker-end="url(#free)"/>
<text class="leading-name" dy="-12"><textPath href="#way-1" startOffset="37%">git push havn main</textPath></text>
<text class="leading-name near" dy="-12"><textPath href="#way-1" startOffset="71%">git push havn main</textPath></text>
{LIGHT}
{MARKS}
{LIGHTS_NAMES}
<g class="roads" id="roads"><path d="M744 380C695 380 695 302 646 302"/><path d="M744 385C695 385 695 311 646 311"/><path d="M744 390C695 390 695 320 646 320"/><path d="M744 395C695 395 695 329 646 329"/><path d="M744 400C695 400 695 338 646 338"/></g>
<g class="gate"><circle cx="770" cy="390" r="26"/><circle class="rim" cx="770" cy="390" r="22.5"/><path d="M763 383a7 7 0 1 1 14 0 7 7 0 1 1-14 0M757 404c2-13 24-13 26 0"/></g>
<text class="place" x="770" y="438" text-anchor="middle">Visitors</text>
{ship(0, "v41", f"translate(548 {BERTHS[0]}) rotate(0)")}
{ship(1, "v42", "translate(-330 900) rotate(-55)")}
<g class="cranes">{"".join(f'<use href="#crane" transform="translate({x} {y})rotate({turn})"/>' for x, y, turn in CRANES)}</g>
<g class="lamp" id="lamp"><circle r="13"/><path d="M-6 0l4 5 8-10"/></g>
</svg>
"""


def contour_pattern():
    """Contours of no place, for the ground behind other parts of the site. The page gives them their colour."""
    wide, high = 2400, 1100
    field = Raster(lambda x, y: rough(x + 5000, y, 620, 3, 0.4), -40, wide + 40, -40, high + 40, 10)
    fine, index = Pen(0), Pen(0)
    for k in range(-14, 15):
        pen = index if k % 5 == 0 else fine
        for line in contours(field.xs, field.ys, field.values, k * 0.045):
            if lengths(line)[-1] > 160:
                pen.spline(economical(line, 1.4, 12, 70), np.allclose(line[0], line[-1]))
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {wide} {high}" fill="none" stroke="#000">'
            f'<path d="{fine}"/><path stroke-width="2.2" d="{index}"/></svg>\n')


if __name__ == "__main__":
    website = Path(__file__).parents[1] / "website"
    for name, drawing in (("templates/harbour.svg", sheet()), ("style/contours.svg", contour_pattern())):
        (website / name).write_text(drawing, "utf-8", newline="\n")
        print(f"{name}: {len(drawing.encode()) / 1000:.1f} KB")
