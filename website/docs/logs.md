# Logs

Havn keeps what your containers print for 14 days, also after the containers are gone. This page says how to read, search and download those lines, and where they are kept.

Your app has to write its log to its standard output or standard error. Havn does not read log files inside a container.

## Read the newest lines

Open the app and choose **Logs** ([in the demo](demo:/apps/shop/logs)). With **Follow new lines** on, new ones appear as they are written.

```sh
havn logs shop
```

The command prints the newest lines once and ends. It does not follow, and it has no search.

Each line shows when Havn read it and which container wrote it. Lines of scheduled [jobs](jobs.md) are here too: their containers are named after the job, such as `nightly-export-run-17`.

## Find a line

![The log lines of an app, with an error in red, beside the filters for time, process, replica and level.](../pictures/logs.png)

Under **Show**, narrow down what you see:

- **How far back**: **Live**, **Last hour**, **Last 24 hours**, **Last 7 days** or **Last 14 days**.
- **Process** and **Replica**: the lines of one process or one container. A container that no longer exists is marked "(gone)". Jobs are not under **Process**: search for the name of the job.
- **Level**: **Everything**, **Warnings and errors**, or **Errors**.
- **Search**: words in the line, or in the name of the container. Capitals do not matter.

**Live** has only the newest lines, at most 120 of an app. To look further back, choose a longer time. **Search** first looks through the lines on the page. Press **Search the whole range** to look through everything that is kept for that time. You then get the newest 120 lines that match, and how many there are in all. Press **Older lines** to go on to those before them. Lines written since the search are not among them until you press **Fetch again**.

## Download lines

Under **Live**, press **Download these 87 lines**, with your own number in it. This saves what the page shows as a text file, with the time, the container and the text of each line.

For a longer time, press **Download all lines from the last 7 days**, or whichever time you chose. The file then has every line of that time, not only those on the page. With something chosen under **Show**, the button says **Download every match**, and the file has only the lines that fit. A file holds 16 MiB at most. If there is more, it has the newest lines, and the page says how many there are in all.

To take away more than that, copy the files [on the server](#how-long-lines-are-kept).

## How Havn tells errors from the rest

Havn reads the level from the line itself:

- If the line is JSON, from its field `level`, `severity` or `lvl`: a word, or a number as Pino writes it, where 40 is a warning and 50 an error.
- Otherwise from a word at its start, such as `ERROR`, `fatal`, `panic` or `WARN`.
- A Python traceback and a Rust panic count as errors.

Everything else is information, also what is written to standard error, since many programs write everything there. If your errors do not show up under **Errors**, let your app begin such lines with the level.

A line that begins with a space or a tab belongs to the line before it, so a stack trace stays together. So does the last line of a Python traceback, which names the exception. Now and then Havn reads a trace in two parts. The second part is then an entry of its own, with the level of the first.

When a container ended by itself, Havn adds a line that says so, such as `restarted: it exited with code 1`, or that it was killed for running out of memory.

## How long lines are kept

Lines are kept for 14 days. All apps together may use 2 GiB. When there is more, the oldest days are deleted first, and the page says how far back a time you chose still reaches.

The lines of all servers are in Havn's [data directory](data-directory.md), on the server Havn runs on. In the folder `logs` there, each app has a folder of its own, with one file of JSON lines for each day in UTC. Havn does not send them anywhere else. To keep them longer, or to have them in another system, collect those files.

Deleting an app deletes its lines at once.

## When lines are missing

- **A server does not report.** The lines of its containers are missing, and the page says so. Havn fetches them once the server is back.
- **The app holds its output back.** Many languages do that when they do not write to a terminal. In Python, set the [variable](variables.md) `PYTHONUNBUFFERED` to `1`.
- **It is the output of a release command.** That is on the page of [the deploy](deploys.md).
- **It is the output of a one-off command.** That is on the page [Jobs](jobs.md#run-a-command-once).
