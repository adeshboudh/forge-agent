// Run by the browser driver for each tab it opens (`browser.rs`, `--init-page`).
//
// The pointer is the driver's own, made for its videos. Drawing one ourselves
// would mean following every action and page change. The driver has no setting
// for its looks, but an overlay lands in the same shadow root as the pointer,
// so a style sheet in an overlay reaches it. The names `x-pw-action-cursor` and
// its `path` are the driver's internals: look at them again when `DRIVER`
// changes. If they are gone, the driver's plain pointer is what shows.
//
// NAIVE: a page whose content policy forbids inline styles (`style-src`) also
// forbids this sheet, and has the plain black pointer.
const LOOK = `
<svg width="0" height="0">
  <linearGradient id="forge-hot" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#ffb347"/><stop offset="1" stop-color="#ff6b1a"/>
  </linearGradient>
</svg>
<style>
  /* The driver sets left and top at once and hides the jump with a 400 ms
     animation of transform. An important rule outranks an animation, so that is
     switched off and the way there is ours. Different curves for left and top
     bend the path a little, as a hand does. */
  x-pw-action-cursor {
    transform: none !important;
    transition: left 650ms cubic-bezier(.45, 0, .35, 1), top 650ms cubic-bezier(.35, 0, .25, 1);
  }
  /* Drawn on a 512 px square. The shift puts the tip on the clicked point. */
  x-pw-action-cursor path {
    d: path("M128 110A44 44 0 0 1 202 74L433 265A39 39 0 0 1 409 335L327 335A82 82 0 0 0 263 366L213 432A39 39 0 0 1 142 410Z");
    transform: scale(.06) translate(-141px, -77px);
    fill: url(#forge-hot);
    stroke: white;
    stroke-width: 24px;
  }
  @keyframes forge-strike {
    from { transform: scale(.2); opacity: 1; }
    to { transform: scale(1); opacity: 0; }
  }
</style>`;

// Where an action happens that the driver names no point for.
//
// It moves its pointer for the mouse only. Before typing, choosing from a list
// or pressing a key it waits just as long, but the pointer stays where the last
// click was, and a person watching does not see which field is being filled.
async function place(screencast, progress, target, box) {
  if (typeof target.boundingBox === 'function') {
    // A click scrolls to its element, typing does not.
    await target._scrollRectIntoViewIfNeeded(progress).catch(() => {});
    box = await target.boundingBox(progress);
  } else {
    // A key goes to whatever has the focus.
    const context = await progress.race(screencast.page.mainFrame().utilityContext());
    box = await progress.race(context.evaluate(() => {
      const focused = document.activeElement;
      if (!focused || focused === document.body) return null;
      const { x, y, width, height } = focused.getBoundingClientRect();
      return { x, y, width, height };
    }));
  }
  const point = box && box.width && box.height
    ? { x: box.x + box.width / 2, y: box.y + box.height / 2 }
    : screencast._cursorPoint;
  return { point, box: box || undefined };
}

// The step before an action is internal to the driver. It runs in this process,
// so it can be wrapped; nothing in its public interface can move the pointer.
// The same warning as above: look again when `DRIVER` changes. If a name is
// gone, the pointer follows clicks only.
function followEverything(page) {
  const screencast = page._connection?.toImpl?.(page)?.screencast;
  const before = screencast?.onBeforeInputAction;
  if (!before) return;
  screencast.onBeforeInputAction = async function (progress, target, point, box) {
    if (!point) {
      // Decoration only: whatever goes wrong here must not stop the action.
      const found = await place(this, progress, target, box).catch(() => null);
      if (found) ({ point, box } = found);
    }
    return before.call(this, progress, target, point, box);
  };
}

exports.default = async ({ page }) => {
  // Errors are swallowed: the driver would otherwise refuse to open the tab,
  // all for a decoration.
  await page.screencast.showActions({
    cursor: 'pointer',
    // Every action waits this long, so that the pointer is there first.
    duration: 750,
    style: {
      title: 'display: none',
      highlight: 'outline: 2px solid rgba(255, 107, 26, .8); outline-offset: 2px; border-radius: 4px',
      // A ring where the pointer arrives, gone before the click.
      point: 'width: 36px; height: 36px; border-radius: 50%; border: 3px solid #ff6b1a; ' +
        'box-sizing: border-box; opacity: 0; animation: forge-strike 240ms ease-out 510ms',
    },
  }).catch(() => {});
  await page.screencast.showOverlay(LOOK).catch(() => {});
  try { followEverything(page); } catch {}
};
