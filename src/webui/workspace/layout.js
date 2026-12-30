// Where the windows of the workspace go. Only numbers here: no elements, no state.
//
// An arrangement is a key such as 'c1,2'. Its letter says how its groups stand, side by side (c,
// columns) or one below the other (r, rows), and its numbers how many windows each group holds,
// in the other direction: 'c1,2' is one window on the left and two stacked on the right.
// The shares that windows have of the room are { o: [of each group], i: [[in a group], …] }.

const WK_GAP = 8; // between two windows: the splitter is there
const WK_MIN = [340, 240]; // a window is never smaller
const WK_COMFORT = [420, 320]; // what a new window needs, so that nobody ends up with six tiny ones

/// The arrangements for a number of windows, the usual one first.
const WK_LAYOUTS = {
  1: [['c1', 'Full']],
  2: [['c1,1', 'Side by side'], ['r1,1', 'Stacked']],
  3: [['c1,2', 'One large, two small'], ['r1,2', 'One on top'], ['c1,1,1', 'Three columns']],
  4: [['c2,2', 'Two by two'], ['c1,3', 'One large, three small'], ['r1,3', 'One on top'], ['c1,1,1,1', 'Four columns']],
  5: [['r3,2', 'Three and two'], ['r2,3', 'Two and three'], ['c1,2,2', 'One large, four small'], ['r2,2,1', 'Two, two and one']],
  6: [['r3,3', 'Three by two'], ['r2,2,2', 'Two by three'], ['c1,3,2', 'One large, five small']],
};

const wkGroups = (key) => key.slice(1).split(',').map(Number);
const wkEven = (n) => Array(n).fill(1 / n);

/// The shares that an arrangement starts with: a window that has a group for itself is the large one.
function wkShares(key) {
  const groups = wkGroups(key), n = groups.length;
  const large = n > 1 && groups[0] === 1 && groups[1] > 1;
  const first = key[0] === 'r' ? .54 : n > 2 ? .44 : .58;
  return { o: large ? [first, ...Array(n - 1).fill((1 - first) / (n - 1))] : wkEven(n), i: groups.map(wkEven) };
}

/// Shares that were kept, if they fit this arrangement; else those that it starts with.
function wkCheckShares(key, kept) {
  const start = wkShares(key);
  const good = (list, like) => Array.isArray(list) && list.length === like.length && list.every((x) => x > .02 && x < 1.01)
    && Math.abs(list.reduce((a, b) => a + b, 0) - 1) < .02;
  return kept && good(kept.o, start.o) && Array.isArray(kept.i) && kept.i.length === start.i.length && kept.i.every((l, k) => good(l, start.i[k])) ? kept : start;
}

/// Cut `length` into parts by their shares, on whole pixels: [[begin, size], …].
function wkCut(shares, length) {
  const room = Math.max(0, length - WK_GAP * (shares.length - 1));
  let sum = 0;
  return shares.map((share, k) => {
    const from = Math.round(sum * room);
    sum += share;
    return [from + k * WK_GAP, Math.round(sum * room) - from];
  });
}

/// The places of the windows, and of the bars between them that change the shares. A bar has the
/// group it is in (null between two groups), and stands after its part `at`.
function wkPlaces(key, shares, width, height) {
  const cols = key[0] === 'c', rects = [], bars = [];
  const rect = (a, la, b, lb) => (cols ? { x: a, y: b, w: la, h: lb } : { x: b, y: a, w: lb, h: la });
  const outer = wkCut(shares.o, cols ? width : height);
  outer.forEach(([a, la], g) => {
    const inner = wkCut(shares.i[g], cols ? height : width);
    inner.forEach(([b, lb], k) => {
      rects.push(rect(a, la, b, lb));
      if (k + 1 < inner.length) bars.push({ ...rect(a, la, b + lb, WK_GAP), group: g, at: k, across: !cols });
    });
    if (g + 1 < outer.length) bars.push({ ...rect(a + la, WK_GAP, 0, cols ? height : width), group: null, at: g, across: cols });
  });
  return { rects, bars };
}

/// How well an arrangement fits: 1 and more when no window is below the size `min`.
function wkFit(key, width, height, min = WK_MIN, shares = wkShares(key)) {
  return Math.min(...wkPlaces(key, shares, width, height).rects.map((r) => Math.min(r.w / min[0], r.h / min[1])));
}

/// The usual arrangement for `n` windows in this room: the first that fits, else the one that fits best.
function wkBest(n, width, height) {
  const keys = WK_LAYOUTS[n].map(([key]) => key);
  return keys.find((key) => wkFit(key, width, height) >= 1)
    || keys.reduce((a, b) => (wkFit(b, width, height) > wkFit(a, width, height) ? b : a));
}

/// Whether what somebody chose for a larger room will do in this one: no window gets smaller than
/// it has to. The sizes are whole pixels, so a little less is no matter.
const wkGood = (fit, usual) => fit >= Math.min(1, usual) - .01;

/// How many of `n` windows there is room for.
function wkRoom(n, width, height, min = WK_MIN) {
  while (n > 1 && !WK_LAYOUTS[n].some(([key]) => wkFit(key, width, height, min) >= 1)) n--;
  return n;
}

/// Move a bar by `by`, a share of the whole length: what one side gains, the other loses. Neither
/// gets less than `least`, or than it has when that is less already.
function wkMoveBar(shares, { group, at }, by, least) {
  const list = group == null ? shares.o : shares.i[group];
  const sum = list[at] + list[at + 1], low = Math.min(least, list[at], list[at + 1]);
  const first = Math.min(sum - low, Math.max(low, list[at] + by));
  const next = list.map((x, k) => (k === at ? first : k === at + 1 ? sum - first : x));
  return group == null ? { ...shares, o: next } : { ...shares, i: shares.i.map((l, g) => (g === group ? next : l)) };
}
