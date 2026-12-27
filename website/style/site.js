// What the pages do beyond showing text: search, copying commands, the menu
// on small screens, and the demo's frame. Everything can be read without it.

const root = document.currentScript.dataset.root;

function element(name, attributes = {}, ...children) {
  const made = document.createElement(name);
  for (const [attribute, value] of Object.entries(attributes)) made.setAttribute(attribute, value);
  made.append(...children);
  return made;
}

// ---- copying ----

// A browser has no clipboard for a page that came over plain http.
const copyable = navigator.clipboard ? document.querySelectorAll('.code:not([data-language="text"])') : [];
for (const block of copyable) {
  const button = element("button", { type: "button", class: "copy" }, "Copy");
  button.addEventListener("click", async () => {
    const code = block.querySelector("code").cloneNode(true);
    // Not every shell takes a comment after a command.
    if (block.dataset.language === "sh") code.querySelectorAll(".comment").forEach((one) => one.remove());
    const lines = code.textContent.split("\n").map((line) => line.trimEnd());
    // Where a comment stood on a line of its own, nothing is left.
    const text = block.dataset.language === "sh" ? lines.filter(Boolean) : lines;
    await navigator.clipboard.writeText(text.join("\n").trim());
    const said = (words, done) => { button.textContent = words; button.classList.toggle("done", done); };
    said("Copied", true);
    setTimeout(() => said("Copy", false), 1500);
  });
  block.append(button);
}

// ---- the menu ----

const menu = document.querySelector("[data-menu]");
if (menu) {
  menu.hidden = false;
  menu.addEventListener("click", () => {
    menu.setAttribute("aria-expanded", menu.getAttribute("aria-expanded") !== "true");
  });
  // The menu stays where it was from page to page, with the open page in
  // sight, and without moving the page itself.
  const list = document.querySelector(".menu");
  const here = list.querySelector("[aria-current]");
  list.scrollTop = Number(sessionStorage.getItem("menu") ?? 0);
  if (here && (here.offsetTop < list.scrollTop + 40 || here.offsetTop > list.scrollTop + list.clientHeight - 60)) {
    list.scrollTop = here.offsetTop - list.clientHeight / 2;
  }
  addEventListener("pagehide", () => sessionStorage.setItem("menu", list.scrollTop));
}

const onPage = document.querySelector(".on-page");
const places = [...document.querySelectorAll(".on-page li a")];
if (places.length) {
  const headings = places.map((link) => document.getElementById(link.hash.slice(1)));
  let current;
  const mark = () => {
    // At the end of the page the last heading may not reach the top.
    const atEnd = innerHeight + scrollY >= document.documentElement.scrollHeight - 4;
    const now = atEnd ? places.length - 1 : headings.findLastIndex((heading) => heading.getBoundingClientRect().top < 140);
    if (now === current) return;
    current = now;
    places.forEach((link, i) => link.setAttribute("aria-current", i === current));
    const place = places[current]?.offsetTop ?? 0;
    onPage.scrollTo({ top: place - onPage.clientHeight / 2 });
  };
  onPage.classList.add("follows");
  addEventListener("scroll", mark, { passive: true });
  mark();
}

// ---- day and night ----

// Which of the two the page shows is the system's choice, until somebody
// presses the switch. The head of every page looks up what they chose.
const lightSwitch = document.querySelector("[data-light]");
const isDark = () => {
  const chosen = document.documentElement.style.colorScheme;
  return chosen ? chosen === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
};
const nameSwitch = () => {
  const words = isDark() ? "Show the site by day" : "Show the site by night";
  lightSwitch.setAttribute("aria-label", words);
  lightSwitch.title = words;
};
lightSwitch.hidden = false;
lightSwitch.addEventListener("click", () => {
  const light = isDark() ? "light" : "dark";
  document.documentElement.style.colorScheme = light;
  try { localStorage.setItem("havn-light", light); } catch { /* It holds for this page. */ }
  nameSwitch();
});
nameSwitch();

// ---- search ----

const opens = document.querySelectorAll("[data-search]");
let search;

// What is shown before anything is typed.
const OFTEN = ["docs/install/", "docs/first-app/", "docs/cli/", "docs/troubleshooting/"];

/** The passages that have every word, the best first. */
function find(words) {
  const scored = [];
  for (const passage of window.havnPassages) {
    const places = [
      [passage.page.toLowerCase(), 6],
      [passage.heading.toLowerCase(), 8],
      [passage.text.toLowerCase(), 1],
    ];
    let score = 0;
    for (const word of words) {
      const found = places.reduce((sum, [text, worth]) => {
        const at = text.indexOf(word);
        if (at < 0) return sum;
        // A word's beginning is worth more than its middle.
        return sum + (at === 0 || !/[\p{L}\p{N}]/u.test(text[at - 1]) ? 2 * worth : worth);
      }, 0);
      if (!found) { score = 0; break; }
      score += found;
    }
    if (score) scored.push([score, passage]);
  }
  return scored.sort((a, b) => b[0] - a[0]).slice(0, 12).map(([, passage]) => passage);
}

/** The part of a text around the first of the words. */
function around(text, words) {
  const at = Math.min(...words.map((word) => text.toLowerCase().indexOf(word)).filter((at) => at >= 0));
  // From the beginning of a word to the end of one.
  const from = Number.isFinite(at) && at > 50 ? text.indexOf(" ", at - 50) + 1 : 0;
  const to = from + 150 < text.length ? text.lastIndexOf(" ", from + 150) : text.length;
  return (from ? "… " : "") + text.slice(from, to) + (to < text.length ? " …" : "");
}

/** A text with the words that were looked for marked in it. */
function marked(text, words) {
  if (!words.length) return [text];
  const any = new RegExp(`(${words.map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "gi");
  return text.split(any).map((part, i) => (i % 2 ? element("mark", {}, part) : part));
}

/**
 * The dialog. What is chosen moves with the arrows while the focus stays in
 * the input, so the roles tell a screen reader (as a combobox does). An id
 * with `_` is never one of a heading.
 */
function makeSearch() {
  const input = element("input", {
    type: "search",
    placeholder: "Search the documentation",
    autocomplete: "off",
    role: "combobox",
    "aria-label": "Search the documentation",
    "aria-autocomplete": "list",
    "aria-controls": "search_found",
  });
  const list = element("div", { id: "search_found", role: "listbox", "aria-label": "Found" });
  const nothing = element("p", { role: "status" });
  const keys = element("p", { class: "keys", "aria-hidden": "true" });
  keys.innerHTML = "<span><kbd>↑</kbd> <kbd>↓</kbd> choose</span><span><kbd>Enter</kbd> open</span><span><kbd>Esc</kbd> close</span>";
  const dialog = element("dialog", { class: "search", "aria-label": "Search" }, input, list, nothing, keys);
  let chosen = 0;

  const choose = (at) => {
    const links = [...list.children];
    chosen = Math.max(0, Math.min(at, links.length - 1));
    links.forEach((link, i) => link.setAttribute("aria-selected", i === chosen));
    links[chosen]?.scrollIntoView({ block: "nearest" });
    input.setAttribute("aria-expanded", links.length > 0);
    input.setAttribute("aria-activedescendant", links[chosen]?.id ?? "");
  };
  const show = () => {
    // It has begun to load, and calls this again.
    if (!window.havnPassages) return;
    const words = input.value.toLowerCase().split(/\s+/).filter(Boolean);
    const found = words.length ? find(words) : window.havnPassages.filter((passage) => OFTEN.includes(passage.path));
    list.replaceChildren(
      ...found.map((passage, i) => {
        const name = marked(passage.heading, words);
        if (passage.heading !== passage.page) name.push(element("i", {}, ` in ${passage.page}`));
        const link = element(
          "a",
          { id: `search_${i}`, role: "option", tabindex: -1, href: root + passage.path },
          ...name,
          element("small", {}, ...marked(around(passage.text, words), words)),
        );
        // On the page it leads to, the dialog would stay open.
        link.addEventListener("click", () => dialog.close());
        return link;
      }),
    );
    nothing.textContent = words.length && !found.length ? "Nothing has all of these words." : "";
    choose(0);
  };
  input.addEventListener("input", show);
  dialog.addEventListener("keydown", (event) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
    if (step) { event.preventDefault(); choose(chosen + step); }
    if (event.key === "Enter") list.children[chosen]?.click();
  });
  // Not on a click: selecting the words and letting go outside is one too.
  dialog.addEventListener("mousedown", (event) => {
    if (event.target !== dialog) return;
    event.preventDefault(); // or the focus would not go back to the button
    dialog.close();
  });
  document.body.append(dialog);

  // What there is to search is only fetched now.
  const passages = element("script", { src: `${root}search.js` });
  passages.addEventListener("load", show);
  document.head.append(passages);
  return { dialog, input };
}

function openSearch() {
  search ??= makeSearch();
  if (!search.dialog.open) search.dialog.showModal();
  search.input.select();
}

for (const open of opens) {
  open.hidden = false;
  open.addEventListener("click", openSearch);
}
addEventListener("keydown", (event) => {
  const typing = event.target.closest?.("input, textarea, select, [contenteditable]");
  const asked = event.key === "/" && !event.ctrlKey && !event.metaKey && !event.altKey;
  if ((asked && !typing) || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k")) {
    event.preventDefault();
    openSearch();
  }
});

// ---- the demo ----

const demo = document.querySelector("[data-app]");
if (demo) {
  // What is behind the # is the page of the web UI to open.
  const show = () => { demo.src = demo.dataset.app + (location.hash || "#/"); };
  show();
  addEventListener("hashchange", () => {
    // Put back in, the frame starts anew. A new address for the one that is
    // there would be a second step for the browser's Back.
    demo.remove();
    document.querySelector("main").append(demo);
    show();
  });
}
