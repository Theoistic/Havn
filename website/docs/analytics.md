# Analytics

See how much of the time your apps were up, what went wrong and for how long, how fast they answered, and when they are busy.

Open **Analytics** ([in the demo](demo:/analytics)) and choose a **Period**: 7 days, 30 days, 90 days or 13 months. There is nothing to set up. Response times and failed requests are measured by Havn's [reverse proxy](domains.md), so they are missing if you run Havn without it.

The page is about your servers and apps, not about your visitors: Havn does not track who visits your apps or which pages they open.

## Read the figures at the top

| Figure | What it means |
|---|---|
| **Known to be up** | The share of the time in which your apps were certainly running. It is never rounded up to 100% |
| **Incidents** | How many times something went wrong, by cause |
| **Servers not reporting** | How many times a server fell silent, and for how long in all |
| **Response time, p95** | On a normal day, 95% of the requests are answered faster than this. It is an average over the apps from the last 24 hours, whatever period you choose |
| **Failed requests** | The share of requests that were answered with a server error (500 to 599) |

When a server falls silent, Havn cannot see its containers. The apps that run only there are then **not known**, which is neither up nor down, and is shown as a figure of its own. "Known to be up" is what is left of 100% after both.

## Compare your apps

![The figures of the last 7 days above a strip for each app and server that shows when it was up.](../pictures/analytics.png)

**Availability** has a strip for each app and each server, from the start of the period on the left to now on the right. Green is up, red is known to be down, and grey is not known. Where the strip is blank, the app or Havn itself did not exist yet.

**By app** has the same in numbers, with the restarts and the usual response time of each app. Only apps that have been deployed are listed, and an app counts from the day it was created.

The charts below show response time, failed requests and container restarts over the period.

## Find out what went wrong

**Incidents** lists each time something went wrong. The time up and down is worked out from this list. Choose a **Cause** to see only one kind:

| Cause | When it counts | What it does to the figures |
|---|---|---|
| Server not reporting | From when Havn noticed. The time in which Havn itself did not run counts too | Apps that run only there are not known |
| App down | None of its containers has run for 10 s, and it should | The app is down |
| Restart loop | One container restarted 3 times within 10 minutes | None |
| Deploy failed | From its start to its end | None: the release before it goes on serving |

An app that you stopped is not down, and neither is one that shows its maintenance page.

Incidents are not the same as [alerts](alerts.md). An alert goes out to people, and some alerts are only raised after a while. The list here also has what was over too soon for one.

## See when your apps are busy

**Load by weekday and hour** shows how much CPU your apps used in each hour of the week, as a share of the busiest one, over the last 31 days. It helps you choose a quiet hour for an upgrade. It is about CPU, not about the number of requests, and in the time zone of the installation.

For what a single container uses right now, open the app or [Fleet](fleet.md).

## How far back it goes

- Incidents, and the time up and down: 13 months.
- Response times and failed requests: 7 days. In a longer period, the charts are empty before that.
- Nothing from before Havn was installed. The page says from which day on it counts.

Requests to Havn's own web UI are not counted. Neither are requests that reach an app without going through Havn's proxy.

> [!NOTE]
> The demo also shows when an app was slow, and what each release did to response times. A server does not record either.
