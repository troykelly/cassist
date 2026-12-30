# The portal's staging host

Prepared, not deployed. Nothing answers at `staging.cassist.app` yet. The empty Worker exists since
26 December 2026, without any address.

One page that says STAGING, and its style sheet. Every other address, those of sign-in and
billing included, answers 404. Those parts come here when they are finished and reviewed.
Nothing here is for customers, and production has no configuration here.

| File | What it does |
| --- | --- |
| [`site.mjs`](site.mjs) | The answers. No answer repeats anything of the request |
| [`worker.mjs`](worker.mjs) | What Cloudflare runs |
| [`check-runtime.mjs`](check-runtime.mjs) | Sends marked values through Cloudflare's local runtime and looks for them in what it prints and answers. CI runs it on the files that go out |
| [`deliver.mjs`](deliver.mjs) | Host, Worker and settings as constants; delivers, compares, goes back. It sends [`staging.css`](staging.css) as the only style sheet, served at `/portal.css`. The staging sheet preserves the original screen independently of billing design changes |
| [`begin.mjs`](begin.mjs) | Makes the empty Worker once, and the workflow's key |

## Delivery

Only the workflow [`portal-staging.yml`](../../../.github/workflows/portal-staging.yml) delivers, started
by hand. It is the one exception in the [release policy](../../../docs/releases.md). It uses no
package: `deliver.mjs` calls Cloudflare's API itself, because this step holds a key.

1. It stops unless its commit is the head of `main` and every Scaffold run of it passed.
2. It switches logs and traces off, reads that back, and notes what is live now.
3. It uploads our three files, makes that version live, and sets our one route.
4. It succeeds only if Cloudflare names our version as the live one, shows our bindings and
   shows that logs, traces and other addresses are off (while all is off it shows defaults for the
   finer settings, so those are only sent), if no other route of the zone
   changed, and if the host serves exactly our files, headers and 404 answers. What an
   answer to a change says does not count.
5. The next step always runs, also after an error, a time limit or a cancellation. If the
   delivery was not confirmed, it makes the version before live again, or takes the route
   away if there was none, and proves that in the same way. It tries again for more than two
   minutes, and sends again what is still missing. If somebody else made a version live
   meanwhile, it changes nothing and fails.

**When going back is not certain:** if GitHub's machine dies, step 5 does not run. After a
cancellation GitHub ends every step after five minutes; step 5 needs less. If it did not run or
says FAILED, start `off` first. Do not deliver again before that: the next delivery would take
the bad version for the good one before it.

`off` takes our route away. The host then shows no page. The Worker stays, without this address. It
needs only the zone and our route, and names everything else that is unclear afterwards.
There is no database yet. With the first one, going back needs a new look: Cloudflare cannot go
back to a version from before a database class was added.

## What is not proven about logs

We read back that logs and traces are off. We also send a second lock, for the case that somebody
switches them on later: no log of each request, and no query in an address. While all is off,
Cloudflare shows its own defaults there, so we cannot confirm that lock. Nothing looks between two
deliveries either. That is no matter for this page. Before sign-in comes here: switch logs on once
at a test Worker with these settings and read what they show, and look at the settings regularly.

## The key

The Cloudflare token is limited to this one Worker (`Individual Workers Editor`) and to reading
this zone and changing its routes. It ends after 30 days. It is the only secret of the GitHub
environment `portal-staging`, named `PORTAL_STAGING_CLOUDFLARE_KEY`; the environment opens for
`main` only. `deliver.mjs` refuses a token that can see any other Worker or zone. **What stays:**
with this token somebody could route any address of `cassist.app` to this Worker. The code
compares the zone's other routes before and after. Cloudflare says that this right
[cannot create or delete Workers](https://developers.cloudflare.com/workers/authorization/workers/#workers-roles);
we have not tried that.

The agent that looks after the portal renews it, not the owner: before a delivery, if fewer than
seven days are left. It does so on its own machine, never on GitHub, with [`begin.mjs`](begin.mjs):

1. `short` makes a token for two hours. Only this step needs the account's wide access, which that
   agent reads for this moment and writes nowhere.
2. `key` makes the new token and tries it. It must reach our Worker and our routes. Other Workers,
   other zones, their routes, DNS records and tokens must refuse it. If one does not, or does not
   answer, the token is taken back and never handed out. It goes through a pipe into the
   environment's secret.
3. `end` takes the short token back, at once. Then the old key is deleted. The short token lasts less
   long than the wide access, but is not much narrower: it can make other tokens, and those do
   not end with it.

If a pipe breaks, a token exists that nobody has. Its name begins with `cassist-portal-staging` and
holds the time of its end, so it can be found and deleted. A token that has ended stops the
workflow before it changes anything.

## Before the first deployment

- The environment `portal-staging`, open for `main` only. Only an admin of the repository can make
  it. Do not start the workflow before: GitHub would then make the environment itself, open for
  every branch. Read the rule back before the key goes in.
- The key can only be made for a Worker that exists. So `begin.mjs worker` makes the empty Worker
  once, with the short token and outside of the workflow. The owner's approval of this
  site covers that. It answers 503, carries our mark, and has no address, no route and no logs.
- The DNS record, one proxied `AAAA` `100::`, in the repository that owns the zone. A custom
  domain is not used, because Cloudflare would then make the record by itself.
- After it: marked values sent to the real host, and Cloudflare's stored logs read, because the
  local runtime cannot show what Cloudflare itself keeps. Also `wrangler tail`, which shows live
  requests to people in the account, and headers that Cloudflare adds.
- One delivery that fails on purpose really goes back.
