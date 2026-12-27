# Domains, redirects and maintenance

Serve an app at your own domain, send visitors of one name on to another, and show a page while you work on the app.

Every app has an address from the start: its name in front of the domain you gave Havn for apps, such as `shop.apps.example.com`. That address cannot be removed. Beside it, an app can have as many domains of your own as you like.

All of this is done in the web UI or through [the HTTP API](http-api.md). There is no command for it. It needs Havn's proxy, the part of Havn that answers visitors on ports 80 and 443. The proxy runs if you installed Havn with `install.sh`. If you start Havn by hand, add `--proxy`.

## Add a domain

1. At your DNS provider, point the name at Havn's server. Either
   - an A record with the server's public address, such as `203.0.113.10`, or
   - a CNAME record with the app's own address, such as `shop.apps.example.com`.
2. Open the app, tab **Domains**, and press **Add a domain**.
3. Type the name alone, such as `shop.example.com`, and press **Add domain**.

The tab shows the values for your server under **Pointing a name here**; the demo has [an app with two domains](demo:/apps/shop/domains). You can do the steps in any order, and before the first deploy too.

![The domains of an app with their state and certificate, a redirect, and what to enter at the DNS provider.](../pictures/domains.png)

Havn looks the name up every minute until it leads to your server. Then it gets a certificate for it, and sends visitors who come over plain http on to https. Until the certificate is there, the name answers over plain http. [Certificates](https.md) says what a certificate needs, and what to do when none arrives.

> [!NOTE]
> Havn also answers over IPv6 if the server has an IPv6 address. You can then add an AAAA record with it. Otherwise make sure that there is none: every address the name has must be this server's, or Havn waits with the certificate.

### Read the state of a domain

| State | What it means |
|---|---|
| Checking DNS | Havn has not yet seen where the name leads |
| Points elsewhere | The name has an address that is not this server's. The page shows which, and says if it comes from an AAAA record. Correct or delete that record, then press **Check now** or wait a minute |
| Getting a certificate | The name is right, and Let's Encrypt was asked |
| 1 proxy target, 2 proxy targets | It works: requests go to that many containers |
| No ready targets | No container of the app is ready for visitors: it is stopped, starting or not healthy. See [Health checks](health-checks.md) |
| Not deployed | The app has nothing to answer with yet |
| Redirects to … | Visitors are sent on to that name |
| Maintenance | Visitors get the maintenance page |
| Proxy off | Havn was started without its proxy |

The other states are about certificates: see [When there is no certificate](https.md#when-there-is-no-certificate).

Once a name was right, Havn does not look it up again. If its record is changed later, you only notice when the certificate cannot be renewed. A name with [a certificate of your own](https.md#use-a-certificate-of-your-own) is not looked up either.

To check a name, Havn compares its addresses with [`public_address`](settings.md#public-address) and with the server's own IPv6 addresses. If `public_address` is not set, Havn says so on the page and asks for a certificate without checking. The A record that the page shows is then not the one for your server.

### What is refused

- A name with `https://` or a path. Type the name alone.
- An IP address, or a name with one part only, such as `shop`.
- A name under the domain for apps, such as `new.apps.example.com`: Havn gives those out itself.
- A name another app has. Remove it there first.
- The address of Havn itself.

## Add a wildcard domain

`*.example.com` stands for every name with exactly one part in front: `eu.example.com`, but neither `example.com` nor `a.b.example.com`. Add it like any other domain. The `*` can only be the first part.

If another domain, of this or another app, names an address in full, that one wins over the wildcard.

The certificate of a wildcard needs access to your DNS provider: see [Get a wildcard certificate](https.md#get-a-wildcard-certificate).

## Send one name on to another

A common use is to send `www.example.com` on to `example.com`.

1. Add both names as domains of the app.
2. Under **Redirects**, press **Add a redirect**.
3. Choose **From** and **To**, and press **Add redirect**.

**From** is one of the app's domains, and may be a wildcard. **To** is another of them, but not a wildcard, or the address the app has from the start.

Paths stay: `/prices` on one name leads to `/prices` on the other. The answer is a permanent redirect (status 308), so browsers remember it. Visitors are sent to https if the second name has a certificate, and to plain http if not. The first name has a certificate of its own, so that nobody gets a warning on the way.

Several names can be sent on to the same one. Redirects do not follow each other: a name that visitors are sent to cannot send them on to a third.

**Remove redirect** ends one at once. The name then shows the app again.

## Serve plain http

While a name has a certificate, visitors who come over http are sent on to https. To answer them over http as well, for an old device for example, switch off **Send http to https for …** under **Plain http**. Each name has a switch of its own.

## Remove a domain

Press **Remove** beside the domain, then **Remove domain**.

> [!WARNING]
> Visitors of the name get an error from that moment, unless a wildcard domain covers it. Its certificate and key are deleted, also one you uploaded, and Havn keeps no copy. Redirects from and to the name go too.

You can add the name again at any time. It then needs a new certificate, and [the limits on those](https.md#know-the-limits) still count.

## Show a maintenance page

You do not need this for [a deploy](deploys.md), which does not interrupt visitors.

1. Open the app, tab **Scaling and health**. The app has to have been deployed once.
2. Under **Maintenance**, press the switch **Maintenance page**, then **Switch maintenance on**.

Every visitor, at every name of the app, now gets a page that says "Down for maintenance", with status 503. Names that redirect still do. The containers, scheduled jobs and one-off commands go on: only web requests are held back.

It does not end by itself. Press the switch again, and visitors are let in at once.

## What visitors see when something is wrong

Havn's proxy answers with a page of its own when it cannot get one from the app:

| Status | Page | Why |
|---|---|---|
| 404 | Nothing here | No app has this name |
| 502 | Bad gateway | The app closed the connection or could not be reached |
| 503 | Not available right now | No container of the app is ready |
| 504 | Gateway timeout | The app did not begin to answer within 60 seconds |

A 404 that looks different comes from your app. Over https, a name without a certificate gets none of these pages: the browser says that it cannot connect.

## Use a CDN or another proxy in front

If a CDN answers for the name, the name leads to the CDN and not to Havn. The domain then stays at "Points elsewhere", and Havn asks for no certificate. So that the CDN can reach Havn over https, [upload a certificate](https.md#use-a-certificate-of-your-own). Havn then stops asking where the name leads.

The app sees the address of the CDN instead of the visitor's: see [What an app finds in its container](app-environment.md).
