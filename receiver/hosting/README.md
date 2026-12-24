# Hosting the Cast receiver page

Prepared, not deployed. Nothing answers at these addresses yet.

The page is static files on Cloudflare, on a host of its own: `cast.cassist.app`, and
`cast-staging.cassist.app` for trials. It loads Google's script, so it must not share
an origin with the customer portal. [`wrangler.jsonc`](wrangler.jsonc) has no Worker
script. So no Worker runs, there is no Worker log, and Cloudflare does not charge for the
requests. The files set no cookie. What the settings of the zone add, such as statistics
or protection against robots, is outside of these files.

```sh
node receiver/build.mjs receiver/hosting/page     # comes with the page itself; empty the folder first
node receiver/hosting/prepare.mjs receiver/hosting/page
wrangler deploy --dry-run --env staging --config receiver/hosting/wrangler.jsonc
wrangler deploy --dry-run --env production --config receiver/hosting/wrangler.jsonc
```

Without `--env` the command stops with an error, so nobody replaces the live page by
forgetting it.

[`prepare.mjs`](prepare.mjs) accepts exactly the 13 files of the page and nothing else: no
hidden file, none left over from an older build, and none that would make Cloudflare do
more than serve files. A new file of the page is first named there. It also demands the
reviewed security policy in the page and writes it into the response headers, plus
`frame-ancestors 'none'`, which a page cannot set for itself.

A device keeps the files and asks at each start whether they changed. That is one short
answer without content for each of the 13 files. So a new page is used at the next start.

## Delivery

```sh
node receiver/hosting/deliver.mjs record receiver/hosting/page record.json
node receiver/hosting/deliver.mjs deliver receiver/hosting/page record.json staging
```

`record` writes the SHA-256 and size of all 14 files, `_headers` included, of the
configuration, and the version of wrangler. `deliver` is a trial that uploads nothing.
Only with `--deploy` at the end it delivers. [`deliver.mjs`](deliver.mjs) then

1. stops if a file, the configuration or the version of wrangler is not the approved one,
   and uploads exactly the bytes that it has checked, without building;
2. gives the upload a mark: the checksum of these files, and a number for this try;
3. counts only a deployment that wrangler finished. wrangler makes the files live first and
   sets the addresses after that, so a host that serves the files proves too little. One
   failure is tried again once. A second delivery of the same files does all of it again;
4. compares what the host serves with the approved bytes and headers, and that it sets no
   cookie, does not show `_headers` and leads from HTTP to HTTPS. It waits for two minutes
   at most;
5. fails if anything differs. It then goes back to the last version with other files, but
   only if its own upload is live. If somebody else's version is live, or if the upload
   changed nothing, it changes nothing and names the live version. After going back it reads
   which version is live. If the same files were live and right before it began, it never
   puts older ones in their place, and if the host does not answer then, it does not begin.

A few seconds stay between reading and going back. So only one delivery to a place may run
at a time. Inside the release workflow its lock `cassist-release` is enough. A delivery that
starts elsewhere, such as to staging, needs one of its own that lets others wait:
`concurrency: {group: cast-receiver-staging, cancel-in-progress: false, queue: max}`.

It repeats no message of wrangler, because that can name the account.

## Before the first deployment

- The owner's approval of a release that names the target `cast-receiver`. Its entry in
  the [inventory](../../release/inventory/targets.json) stays `planned` until the
  [release workflow](../../release/flow/README.md) carries this record in the approved one
  and starts this script. The script and its files then also belong on the list of what
  decides about a release.
- wrangler installed from a lock file. The record names its checksum, but the script can
  only see the version that it reports.
- A Cloudflare token for these two Workers and this zone only.
- One DNS record for each host in the repository that owns the zone: `AAAA` `100::`,
  proxied. The routes here do nothing without it. Custom domains are not used, because
  Cloudflare would then make the records by itself.
- HTTP leads to HTTPS for both hosts. The routes alone would also answer over plain HTTP.
- On staging: one delivery that fails on purpose really goes back, and
  `wrangler versions view ID --json` shows our mark. Without the mark the script changes
  nothing after a failure, and bad files would stay live.
- On staging: no answer carries `Set-Cookie`, HTTP leads to HTTPS, and the page starts on a
  real device.
- The new address in Google's console, if the owner agrees to it.

## Checked and not checked

`node --test receiver/tests/hosting.test.mjs` checks the preparation and the whole
configuration, `receiver/tests/deliver.test.mjs` the delivery against a made-up Cloudflare.
The trial ran with the real page and the real wrangler. On 24 December 2026 the real page was served by Cloudflare's local
runtime: page, scripts and styles with the right types and headers, `_headers` itself not
served, unknown paths 404, an unchanged file 304 without content. `/index.html` leads to `/`.

Not checked: a real Cast device, a real delivery or way back, hosted Cloudflare, DNS and certificates, and whether
Google's script needs more than the policy allows.
