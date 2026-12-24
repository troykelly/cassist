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

## Before the first deployment

- The owner's approval of a release that names the target `cast-receiver`. Its entry in
  the [inventory](../../release/inventory/targets.json) stays `planned` until delivery,
  verification and the way back exist. The release must hold the SHA-256 of every
  prepared file, `_headers` included, use a fixed version of wrangler, deploy those
  files without building again, compare what the host serves with them, and record the
  previous version for `wrangler rollback`.
- One DNS record for each host in the repository that owns the zone: `AAAA` `100::`,
  proxied. The routes here do nothing without it. Custom domains are not used, because
  Cloudflare would then make the records by itself.
- HTTP leads to HTTPS for both hosts. The routes alone would also answer over plain HTTP.
- On staging: no answer carries `Set-Cookie`, HTTP leads to HTTPS, and the page starts on a
  real device.
- The new address in Google's console, if the owner agrees to it.

## Checked and not checked

`node --test receiver/tests/hosting.test.mjs` checks the preparation and the whole
configuration. On 24 December 2026 the real page was served by Cloudflare's local
runtime: page, scripts and styles with the right types and headers, `_headers` itself not
served, unknown paths 404, an unchanged file 304 without content. `/index.html` leads to `/`.

Not checked: a real Cast device, hosted Cloudflare, DNS and certificates, and whether
Google's script needs more than the policy allows.
