# Decision: separate raw and effective-edge portal admission

Status: private offline contract only. The addresses below are decided. No
deployment, registration, DNS change, live sign-in or active Cloudflare installer
is implied by this decision.

## Addresses

| Environment | Origin | Exact callback |
| --- | --- | --- |
| Production | `https://cassist.app` | `https://cassist.app/_auth/callback` |
| Staging | `https://staging.cassist.app` | `https://staging.cassist.app/_auth/callback` |

Nothing answers at these addresses yet. Each environment must have its own Identity
client, secret, session database and Stripe mode, with nothing shared between them.
The Android client has no address here; it needs a decision of its own.

The production host will also serve the public landing page. A script on any page of
an origin can act as the customer who is signed in there. So the landing page must be
static, with a strict content security policy and no script of a third party. The Cast
receiver page must load Google's script. It gets a host of its own, without cookies.

Each host has one Worker route for the whole host, such as `staging.cassist.app/*`, and
one proxied DNS record that is declared in `aperim/dns`. No Custom Domain: Cloudflare
would then make the DNS record itself, outside of the repository that manages the zone.
"Dedicated" below means that exactly one Worker answers the whole host: the portal's
Worker also carries the landing page's static files. No other Worker, route or project
may answer on that host. A route also answers plain HTTP, so HTTP must lead to HTTPS
before a request reaches the Worker.

## Constraints and decision

The [account contract](identity-contract.md) requires an independently approved
exact callback URI and isolated environment/client scope. [Cloud hosting](architecture.md)
is Cloudflare-only. The existing private raw portal adapter requires the original
origin-form request target. Do not relax that adapter or supply a reconstructed
`Request.url` as its raw target.

Cloudflare's [URL normalization](https://developers.cloudflare.com/rules/normalization/)
always includes some baseline transformations even if zone normalization is
disabled. The [raw URI field](https://developers.cloudflare.com/ruleset-engine/rules-language/fields/reference/raw.http.request.uri/)
can already include HTTP-server normalization; it is immutable during rule
evaluation, not guaranteed to be a wire copy. [Rule phases](https://developers.cloudflare.com/ruleset-engine/reference/phases-list/)
place normalization and URL rewrites before custom WAF rules. Copying a raw
field into a header cannot establish literal origin-form fidelity. The
[original host field](https://developers.cloudflare.com/ruleset-engine/rules-language/fields/reference/http.host/)
and [request header map](https://developers.cloudflare.com/ruleset-engine/rules-language/fields/reference/http.request.headers/)
do not prove literal wire header layout or request-line framing. WAF rules are
available on [all zone plans](https://developers.cloudflare.com/waf/custom-rules/);
buying more rules, regex, or header signing does not correct this limitation.

Introduce a separate effective-edge installer in the same private module. Its
only admission input is the platform-visible serialized URL. It never accepts
a replacement target from the caller, client headers, `Host`, `Forwarded`,
`X-Forwarded-*`, or a route marker. Require exact configured HTTPS origin,
serialized URL equality (no rewriting), exact visible ASCII route, and the
same method constraints as the raw adapter. Do not percent-decode or normalize
path aliases into an authentication route. Start is an empty same-origin POST
to `/_auth/login` with no query. Callback is only GET to the independently
approved `/_auth/callback` with the original **effective** serialized query.
The OIDC core validates bounded decoded query names, uniqueness and values;
there is no query-supplied redirect, canonical escaping or query ordering rule.
This is not a claim that a request invisible to the adapter before normalization
had the approved path spelling. If the edge has already collapsed an alias,
the adapter can only apply the identical security controls to its effective
route. It does not perform an alias fallback. Qualify this equivalence on the
selected deployed ingress before binding; where it cannot be established,
remain inactive.

Both installers share only the private HTTP processing after their distinct
admission checks: CSRF, bounded body and cookie parsing, deadline, OIDC and
one-use replay, trusted session authority and no-store fixed redirects. The
effective-edge installer hands its handler only to a trusted private attachment
port, not a public exported Worker entry. Missing attachment or registration
leaves it unbound. There is no production attachment implementation. The
existing registration flag is an Identity configuration input, not a proof of
Cloudflare deployment or qualification. Private installer ownership is a code
boundary, not by itself attestation of external facts.

## Preconditions for any future activation

Release admission must distinguish approved intent from separately obtained
provider observations, with exact environment, account/zone, origin/hostname,
Worker identity/generation and immutable release/registration binding. Use a
dedicated [route](https://developers.cloudflare.com/workers/configuration/routing/routes/)
with verified exact hostname and TLS, no workers.dev, preview URLs, routes with a
wildcard in the hostname, alternate domain, or public/internal service route to the handler.
Review route precedence, Worker-to-Worker calls, same-zone dispatch and route
chains explicitly; WAF execution on the original browser request is not a
private handler authorization guarantee. There must be no bypass through a
different route, service binding, redirect, rewrite, normalization override or
direct invocation. Pin normalization, route/rule ownership and configuration;
verify effective request semantics across the actual ingress protocol variants,
not just Fetch URL construction in Node. Use raw-field checks only as optional
defense in depth for aliases the platform still exposes. Independently bound
aggregate admission, header/body budgets and route execution, including
uncertain/malformed host, authority and framing handling. Never accept a
client-supplied proof header or infer authority from forwarded values.

Disable caching and raw auth observability for these paths at every layer:
request target/query, cookies, code, token and account/session identifiers
must not appear in logs, traces, analytics, error echoes or redirects to
caller-provided destinations. Qualify no-store and no-referrer responses and
browser cookie behavior. The same approved Identity registration, replay
epoch/time, session fencing and cancellation contracts remain mandatory.

Missing, stale, inconsistent or ambiguous release observations must prevent
installation; distinguish non-activating release checks from authorized
deployment and post-deployment verification. No per-request administrative
API calls, polling, or extra billing/data reads are justified by this choice.
Offline synthetic tests can establish admission and shared processing only,
not hosted routing exclusivity, normalization or observation truth. No real
host probes, browser activation, provider configuration or live route are
introduced here.
