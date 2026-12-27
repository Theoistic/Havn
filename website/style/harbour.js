// The harbour on the home page, which acts out a deploy: the new release
// comes in beside the old one, has to show that it works, takes over the
// visitors a fifth at a time, and only then does the old one leave.

const harbour = document.getElementById("harbour");
const ships = [...harbour.querySelectorAll(".ship")];
const ways = [0, 1].map((berth) => document.getElementById(`way-${berth}`));
const roads = [...document.querySelectorAll("#roads path")];
const lamp = document.getElementById("lamp");
const leading = document.getElementById("leading");
const telling = document.getElementById("telling");
const buttons = [...harbour.querySelectorAll("[data-deploy]")];

const QUAY = 640;
const BERTHS = [320, 460];
// What the lamp beside a new ship shows: three dots, a tick or a cross.
const LAMP = { asking: "M-5.5 0h11.1", good: "M-6 0l4 5 8-10", bad: "M-5-5L5 5M5-5L-5 5" };
const still = matchMedia("(prefers-reduced-motion: reduce)");

// Which berth has the live release, and which version that is.
let live = 0;
let version = 41;
// Whether a deploy is under way.
let sailing = false;

const say = (text) => { telling.textContent = text; };
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

/** Calls `draw` with 0 to 1 over a time. All at once if motion is unwanted. */
function glide(ms, draw) {
  if (still.matches) { draw(1); return wait(ms / 2); }
  return new Promise((done) => {
    const begun = performance.now();
    const beat = (now) => {
      const part = Math.min(1, (now - begun) / ms);
      draw(part * part * (3 - 2 * part));
      part < 1 ? requestAnimationFrame(beat) : done();
    };
    requestAnimationFrame(beat);
  });
}

/** Puts a ship on the way to its berth: at 0 it is out at sea, at 1 in port. */
function sail(berth, part) {
  const way = ways[berth];
  const length = way.getTotalLength();
  const at = way.getPointAtLength(length * part);
  const ahead = way.getPointAtLength(Math.min(length, length * part + 6));
  const turn = part > 0.99 ? 0 : (Math.atan2(ahead.y - at.y, ahead.x - at.x) * 180) / Math.PI;
  ships[berth].setAttribute("transform", `translate(${at.x} ${at.y}) rotate(${turn})`);
}

/** Lays a road from the visitors to a place between the two berths. */
function lay(road, part) {
  const y = BERTHS[0] + (BERTHS[1] - BERTHS[0]) * part + (road - 2) * 9;
  roads[road].setAttribute("d", `M744 ${390 + (road - 2) * 5}C695 ${390 + (road - 2) * 5} 695 ${y} ${QUAY + 6} ${y}`);
}

function light(berth, state) {
  if (!state) { delete lamp.dataset.state; return; }
  lamp.dataset.state = state;
  lamp.querySelector("path").setAttribute("d", LAMP[state]);
  lamp.setAttribute("transform", `translate(446 ${BERTHS[berth]})`);
}

/** Nothing under way. The page shows this already to whoever has no JavaScript. */
function rest() {
  const next = 1 - live;
  sail(live, 1);
  sail(next, 0);
  roads.forEach((_, road) => lay(road, live));
  leading.setAttribute("href", `#way-${next}`);
  ships[live].querySelector("text").textContent = `v${version}`;
  ships[next].querySelector("text").textContent = `v${version + 1}`;
  buttons[0].textContent = `Deploy v${version + 1}`;
}

/** While a deploy is under way the buttons do nothing, but keep the focus. */
function setSailing(now) {
  sailing = now;
  buttons.forEach((button) => button.setAttribute("aria-disabled", now));
}

async function deploy(good) {
  if (sailing) return;
  setSailing(true);
  const from = live;
  const to = 1 - live;
  const [old, fresh] = [`v${version}`, `v${version + 1}`];

  ships[to].dataset.state = "building";
  say(`Havn builds ${fresh} from the code you pushed.`);
  await glide(1500, (part) => sail(to, 0.3 * part));
  delete ships[to].dataset.state;
  say(`${fresh} starts beside ${old}. It gets no visitors yet.`);
  await glide(2600, (part) => sail(to, 0.3 + 0.7 * part));

  light(to, "asking");
  say(`Havn asks ${fresh} for a page until it answers.`);
  await wait(1900);
  if (!good) {
    light(to, "bad");
    say(`${fresh} does not answer, so the deploy ends here.`);
    await wait(2100);
    light(to);
    say(`${fresh} is taken away. ${old} never stopped serving.`);
    await glide(2400, (part) => sail(to, 1 - part));
  } else {
    light(to, "good");
    await wait(900);
    light(to);
    say(`The visitors move to ${fresh}, a fifth at a time.`);
    for (const road of roads.keys()) {
      await glide(420, (part) => lay(road, from + (to - from) * part));
      await wait(180);
    }
    say(`${old} finishes what it was doing, and stops.`);
    await glide(2400, (part) => sail(from, 1 - part));
    live = to;
    version += 1;
    say(`${fresh} is live. You can roll back to ${old} at any time.`);
  }
  rest();
  setSailing(false);
}

rest();
// What moves by itself rests while the chart is out of sight.
new IntersectionObserver(([chart]) => harbour.classList.toggle("away", !chart.isIntersecting)).observe(harbour);
for (const button of buttons) {
  button.hidden = false;
  button.addEventListener("click", () => {
    // Only a deploy that was asked for is read out.
    telling.setAttribute("aria-live", "polite");
    deploy(button.dataset.deploy === "good");
  });
}
// Once by itself, for whoever only looks.
if (!still.matches) setTimeout(() => deploy(true), 1600);
