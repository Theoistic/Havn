# Certificates and https

How Havn gets and renews the certificates your apps need for https, how to get one for a wildcard, and how to use your own.

Havn gets free certificates from [Let's Encrypt](https://letsencrypt.org) and renews them 30 days before they end. Once [the server is ready for it](#make-the-server-ready), a new domain needs nothing but its DNS record.

## Get a certificate for a domain

[Add the domain to the app](domains.md#add-a-domain). Once its name leads to your server, Havn gets the certificate by itself, and from then on sends visitors who come over http to https. The tab **Domains** of the app shows when each certificate ends, or [why there is none](#when-there-is-no-certificate).

Let's Encrypt checks that the name is yours with a request to `http://<domain>/.well-known/acme-challenge/…`, which Havn answers. It does so again for each renewal, so leave the DNS record as it is and port 80 open. The old certificate stays in use until the new one is there, and visitors notice nothing.

## Make the server ready

If you installed Havn with `install.sh` and gave it `--address`, only the second point is left to you.

1. **The proxy runs.** That is the part of Havn that answers visitors. If you start Havn by hand, add `--proxy`.
2. **Ports 80 and 443 can be reached from the internet.** Port 80 is needed for https too, because Let's Encrypt asks there. If a name has an AAAA record, it asks over IPv6, so the firewall has to let that in as well.
3. **Havn knows its public address.** It compares each name with it before it asks for a certificate. The address is in `/etc/havn/havn.toml`:

```toml
public_address = "203.0.113.10"
app_suffix = "apps.example.com"
```

After a change, restart Havn. The containers go on, but visitors get no answer for some seconds, because Havn passes their requests on:

```sh
sudo systemctl restart havn
```

If `public_address` is not set, Havn cannot check where a name leads. It then asks Let's Encrypt straight away, which fails if the name leads elsewhere.

## Cover the addresses of all apps

Every app has an address such as `shop.apps.example.com` from the start. For https there, `app_suffix` in `havn.toml` has to be a domain of yours, with a DNS record for `*.apps.example.com` that leads to your server. There are two ways.

**One certificate for all of them.** Give Havn a credential for your DNS provider. One certificate for `*.apps.example.com` then covers every app, a new one from its first moment. This is the better way: Let's Encrypt gives 50 certificates a week for all names of `example.com` together, and this counts as one.

Go to **Admin > Havn itself**, and under **Havn's own addresses** press **Set the credential**. Or:

```sh
HAVN_DNS_CREDENTIAL=<token> havn dns:set --default-addresses --provider cloudflare
```

[Choose the credential](#choose-the-credential) says what to give it.

**One certificate for each app.** Without a credential Havn gets one for every app, in the same way as for a domain. `public_address` has to be set for this. The certificate is deleted with the app.

If `app_suffix` is not a public domain, such as `localhost` or a name that ends in `.local`, `.lan` or `.internal`, there is no certificate, and the apps answer over plain http.

## Get a wildcard certificate

Let's Encrypt gives a certificate for `*.example.com` only to somebody who can change the DNS of `example.com`. So Havn needs a credential for your DNS provider.

1. [Add the wildcard](domains.md#add-a-wildcard-domain) as a domain of the app.
2. Under **Wildcard domains**, press **Set the credential**.
3. Choose the **DNS provider**, paste the credential, and press **Save credential**.

Or, with the credential in a variable, so that other users of the computer cannot read it in the list of processes:

```sh
HAVN_DNS_CREDENTIAL=<token> havn dns:set shop --provider cloudflare
```

The command waits until the provider has said whether the credential is good. Whether it may also change records only shows with the first certificate.

Each app has a credential of its own, used for the wildcards of that app alone. Leave it in place: each renewal needs it again.

### Choose the credential

Havn has to find your domain at the provider and edit its DNS records. Give the credential no other rights.

| Provider | For `--provider` | What to paste |
|---|---|---|
| Cloudflare | `cloudflare` | An API token for the domain with two permissions: "Zone, Zone, Read" and "Zone, DNS, Edit" |
| Route 53 | `route53` | An access key id and its secret, as `<id>:<secret>`. The key needs `route53:ListHostedZonesByName`, `route53:ListResourceRecordSets` and `route53:ChangeResourceRecordSets` |
| deSEC | `desec` | An API token of the account that has the domain |
| Gandi | `gandi` | A personal access token that may manage the domain's technical settings. The domain has to use Gandi's LiveDNS |

Other providers are not supported. For those, use [a certificate of your own](#use-a-certificate-of-your-own).

Havn locks the credential with [its key](security.md) and never shows it again.

### What Havn does with it

For each certificate, Havn adds a TXT record `_acme-challenge.<domain>` and waits up to 10 minutes until the domain's own name servers answer with it. For that, your server has to be able to ask them on port 53. Then Havn deletes the record again, also when something failed or Havn was restarted in between. If it cannot, because the credential is gone, the [audit log](audit-log.md) names the record that is left, and you can delete it yourself.

### Replace or remove the credential

**Replace the credential** tries the new one first. The old one stays in use until the provider has accepted the new one.

**Remove the credential** makes Havn forget it. Or:

```sh
havn dns:remove shop --yes                    # an app's
havn dns:remove --default-addresses --yes     # the one for the addresses of all apps
```

Wildcard certificates stay in use until they end, and are not renewed. The credential still works at the provider, so delete it there too. When the one for the addresses of all apps is removed, each app gets a certificate of its own, if `public_address` is set.

If the provider stops taking a credential, Havn notices with the next certificate and says so on the page.

## Use a certificate of your own

Do this for a certificate you bought, or when Let's Encrypt cannot reach your server.

1. [Add the domain](domains.md#add-a-domain), then press **Upload a certificate** on the same tab.
2. Choose **For the domain**.
3. Paste the **Certificate**: the whole chain in PEM form, the certificate of the domain first.
4. Paste the **Private key**, also in PEM form.
5. Press **Store certificate**.

Havn checks that the chain is in order, that the key belongs to it, that it covers the domain, and its dates. If anything is wrong, it says what, and nothing is changed. The key is locked like every other secret. A wildcard domain needs a certificate for that same wildcard. The addresses under `apps.example.com` cannot have an uploaded one.

Havn uses the certificate at once, also while the name leads elsewhere, to [a CDN](domains.md#use-a-cdn-or-another-proxy-in-front) for example. From then on it does not check where the name leads.

Havn does not renew this certificate. The page warns you when fewer than 30 days are left; upload the next one in the same way, and it takes the place of the first.

To let Havn see to it from now on, press **Let Let's Encrypt take over** and the name, then **Use Let's Encrypt**. Your certificate stays in use until the new one is there. Then Havn deletes it with its key and keeps no copy.

## When there is no certificate

The state beside the domain and the notice above the list say what is wrong.

| State | What it means, and what to do |
|---|---|
| Checking DNS, Points elsewhere | The name does not lead here yet. See [Add a domain](domains.md#read-the-state-of-a-domain) |
| Getting a certificate | Let's Encrypt was asked. For a wildcard this can take more than 10 minutes |
| No certificate yet | It failed. The page shows what Let's Encrypt answered and when Havn tries again. Correct the cause and press **Try now** |
| Waiting for Let's Encrypt | You reached one of the limits of Let's Encrypt. Havn goes on when the time shown has come |
| Needs a DNS credential | A wildcard without one: see [above](#get-a-wildcard-certificate) |
| DNS credential rejected | The provider refused it. The page shows its answer |
| Trying the DNS credential, DNS credential not tried | Havn waits for the provider, or got no usable answer. It asks again by itself |
| Renewal failing | The certificate still works, and Havn keeps trying |
| Not renewed | A wildcard whose credential is gone. Set a new one |
| Certificate expired | Browsers show visitors a warning. Havn no longer sends http on to https |
| Takeover waiting, Takeover failing | Let's Encrypt cannot replace your own certificate yet, which stays in use |

The usual causes are a firewall that closes port 80, for IPv6 alone perhaps, and a CAA record in your DNS that does not name `letsencrypt.org`.

After a failure Havn waits 10 minutes, then twice as long each time, up to 12 hours. **Try now** asks at once, except while a limit of Let's Encrypt lasts.

You are told in time: the alert **Certificate ending** is raised when 14 days are left. For a certificate that Havn renews, that means that renewing has failed for two weeks. You can change the number: see [Alerts](alerts.md).

## Replace a certificate early

You seldom need this, because Havn renews by itself. Do it when the certificate in use is not right, such as [one for testing](#try-it-without-using-up-the-limits).

1. Open the tab **Domains** of the app. For the addresses of Havn itself, and the one certificate for the addresses of all apps, open **Admin > Havn itself**.
2. Beside the name, press **Get a new certificate**, and press it again when Havn has told you about [the limits](#know-the-limits).

The certificate in use stays until the new one is there, and also if Let's Encrypt refuses.

## Know the limits

- Let's Encrypt gives at most 50 certificates a week for all names of one registered domain together.
- When it says that a limit is reached, Havn pauses every request until the time it was given, or for 3 hours. Names that have a certificate are not affected.
- Havn gets no more than four certificates a week for the same name by itself, because Let's Encrypt gives five. **Get a new certificate** asks all the same.
- Removing a domain or an app and adding it again gets around none of these.

## Try it without using up the limits

Let's Encrypt has a staging service with far higher limits. No browser trusts its certificates, so use it only while you set up a server. In `/etc/havn/havn.toml`:

```toml
acme_directory = "https://acme-staging-v02.api.letsencrypt.org/directory"
```

Restart Havn. `HAVN_ACME_DIRECTORY` and `--acme-directory` do the same.

When you go back, remove the line and restart. Certificates that are already there stay in use until they are due, 30 days before they end. Until you [replace them](#replace-a-certificate-early), browsers go on warning visitors.

## The address of Havn itself

If `public_url` in the [settings](settings.md) begins with `https://`, Havn's own web UI gets its certificate in the same way, and so does `storage_url` for [object storage](object-storage.md). Both answer over https only.

**Admin > Havn itself**, under **Havn's own addresses**, shows how each stands ([in the demo](demo:/admin/system)). Until the first certificate is there, the https address does not open, and the http address shows the page "Not ready yet". Havn's log says what is in the way: where the name leads instead of here, what Let's Encrypt answered, or until when a limit of theirs lasts:

```sh
journalctl -u havn
```

Once you have put the record or the firewall right, restart Havn: it then tries again at once.

No app can have one of these addresses as a domain. If an app has it already when you set the address, Havn does not start and says so in its log. Set the old address again, and remove the domain from the app first.
