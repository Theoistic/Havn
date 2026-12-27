# The website

Havn's website: a home page, a demo that runs in the browser, and the
documentation for the people who use Havn. How Havn is built is in
[CONTRIBUTING.md](../CONTRIBUTING.md) and [docs/architecture.md](../docs/architecture.md).

| Where | What |
|---|---|
| `site.toml` | The site's name, its address, and the order of the documentation |
| `docs/*.md` | The documentation, one file for each page |
| `pictures/*.png` | Pictures of the web UI, made by `tools/site_pictures.py` |
| `templates/` | The home page with its chart (`harbour.svg`), the demo, and the frame around every page |
| `style/` | The look (`site.css`), what the pages do (`site.js`), the icon, and the chart's colours (`harbour.css`) with the deploy it acts out (`harbour.js`) |

## Making it

```sh
cargo xtask site                   # everything, into target/site
cargo xtask site --without-demo    # the pages alone, in a second: for writing
python -m http.server 8700 --bind 127.0.0.1 -d target/site
```

The result is plain files with relative links. Put the folder on any web
server, also below a path of one. Only `404.html`, for lost addresses, has to
know that path: it takes it from the `address` in `site.toml`.

## Publishing it

`.github/workflows/pages.yml` makes the site and puts it on GitHub Pages
whenever something it is made of changes on `main`. Two things are done once:

1. In the repository on GitHub, under **Settings > Pages**, choose **GitHub
   Actions** as the source. Until then the workflow does nothing. For a private
   repository this takes a paid plan, and the site is public all the same.
2. Set `address` in `site.toml` to where the site is: `https://<owner>.github.io/<repository>`,
   or the domain of your own that you gave it there.

The chart on the home page and the contour lines behind other parts
(`style/contours.svg`) are drawn by a program. Change that, not the drawings:

```sh
python tools/site_harbour.py       # needs numpy; the same input gives the same files
```

What moves with the scrolling is all in `site.css`, under "depth". It needs no
script, keeps still for whoever asked their system for less motion, and leaves
the page as it is in browsers that do not know it yet.

The build stops when a link leads nowhere, a page is not listed, or a picture
is not used. `cargo xtask check` checks that too. More tests hold the
documentation against Havn itself:

- every `havn …` line in a `sh` block is a command Havn takes, and
  `docs/cli.md` names every command and option there is;
- `docs/settings.md` names every setting of `havn.toml` and every variable
  and option of `havn server`;
- `docs/ai-agents.md` names every tool agents have;
- every link to the demo leads to a page there.

## Writing a page

A page helps somebody do one thing, or explains one thing.

- **It begins** with a `#` title and one paragraph that says what the page is
  for. That paragraph is shown in the list of pages and in search engines, so
  it has no links and no code.
- **Headings** name what a person wants to do: "Roll back", not "Rollback
  functionality". Use `##`, and `###` below it. Capitals as in a sentence.
- **Both ways.** Say how it is done in the web UI, with the words that are on
  the buttons (**Admin > Tokens**, **Create token**), and with the command
  line, where that can do it. Show the command, then say what it does.
- **What goes wrong.** Say what is refused and why, what happens when a step
  fails, and what cannot be undone. Say plainly what Havn does not do.
- **One home for each fact.** Explain a thing on its own page and link there
  from the others.
- **Only what is true.** The code decides, not older texts. If something was
  never tried against the real service, `docs/limits.md` says so.

The language is plain English with short sentences, in the second person, with
British spelling. No praise ("powerful", "seamless", "simply"), no
exclamation marks, no future plans, no long dashes. Numbers and units as the
web UI writes them.

What Markdown can use, with each paragraph on one line:

- Links to other pages by file, `[Volumes](volumes.md#backups)`, and to a page
  of the demo, `[the deploy page](demo:/apps/shop/deploy)`.
- `sh` blocks for commands, without a prompt. A comment after a command is
  shown quieter. `toml`, `yaml`, `json`, `dockerfile` and `text` for the
  rest. No other name is taken, so that commands are in `sh` blocks, where
  they are checked. In a block that is too wide, the site puts comments above
  their lines.
- `> [!NOTE]` for something easily missed, `> [!WARNING]` for what loses data
  or takes an app down. Rarely more than one on a page.
- Tables, for things that are looked up.
- Pictures: `![What it shows](../pictures/deploy.png)`.
- No HTML. A name in angle brackets, such as `<app>`, goes in backticks.

The examples are about one app, `shop`, on `havn.example.com`, with apps under
`apps.example.com`, the address `203.0.113.10`, the image
`ghcr.io/acme/shop:1.4.2` and the database `shop-db`.
