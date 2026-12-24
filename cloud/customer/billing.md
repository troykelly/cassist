# Subscription billing

Private code, not deployed. It sells one thing: remote control, by month or by year.
Local use never calls it. [`billing.mjs`](billing.mjs) keeps one row for each account
that has pressed a buying button. It needs the portal's SQLite storage, a clock and
Stripe's address.

## Who has access

- **Stripe decides.** A browser's return from the payment page and the contents of an
  event change nothing. Each verified [event](README.md#private-stripe-event-verification)
  only makes the portal ask Stripe. For one account one question runs at a time, and all
  that come meanwhile share the next one. So events may arrive twice, late or in any
  order.
- **Access needs a subscription** with exactly one of our prices, once, **and an invoice
  that is paid.** `active` alone is not enough: Stripe also uses it while a payment is on
  its way.
- **Paid time ends where the lines of the newest paid invoice end.** Only lines with one of
  our prices and a positive amount count. After a change from month to year Stripe can name
  a year that nobody has paid for, and a credit for a replaced year carries that year's
  dates. A newer invoice that is not paid, or not for time, takes nothing away and adds
  nothing.
- **Renewal has two hours** after the paid time. Stripe drafts the new invoice and collects
  it about an hour later. Two hours cover that hour and as much again for Stripe's own
  delay. A subscription that ends with this period has none.
- **A declined payment takes away nothing that was paid before.** Stripe calls the whole
  subscription `past_due` or `unpaid` also when only a change of plan was declined. Access
  holds until the end of the paid time. A declined renewal ends access after the two hours,
  because nothing is paid for the new time. The page's data says `failed` in both cases, and
  `plan` names the plan that Stripe has now, which can be the new one that is not paid.
- **Cancelling** keeps access to the end of the paid time.
- **A full refund of the newest payment** cancels the subscription at once and ends access,
  if the time that it paid for is still running. If an invoice was paid in several parts,
  all of them must be given back. A full refund of an earlier payment changes nothing, and
  neither does a partial refund. Stripe is asked for the newest payment just before the
  end, because an end at Stripe cannot be undone.
- **A dispute in which the bank takes the money** cancels the subscription it paid for at
  once, for whichever period, also while we appeal. An enquiry of the bank changes nothing. A dispute that we
  win does not bring the subscription back; support does that.
- These two rules are the lead's decision of 24 December 2026. The owner may change
  them before launch.

## When Stripe is asked

There is no timer. Only somebody who wants access can cause a question:

- Paid time is confirmed when the last look at the payment is a day old: does the
  subscription still run, and was the payment refunded or taken back? Whoever has paid
  waits two seconds at most for this. If Stripe does not answer, access goes on until the
  paid time and the two hours are over.
- A state that may have become paid (unpaid, unconfirmed, or a payment page of the last
  day) is asked about at most once a minute, ten times, and then once an hour. An event or a
  button starts the ten again. Everybody who asks meanwhile gets the same answer.
  Without one there is no access from outside.

So a lost event is repaired by use: a new payment within a minute or an hour, an end at
Stripe or a refund within a day.

**What stays open:** a lost event about a dispute of an *older* invoice than the newest
paid one. The daily check does not see it, and access goes on. Support looks at Stripe's
list of events that were not delivered, which goes back 30 days, and sends them again
from there.

## Buying

- **No second purchase.** An open payment page is used again. Choosing the other plan
  closes it first. After a declined card the customer comes back to the page he had.
  Whoever has a subscription, also an unpaid one, is sent to Stripe's customer page.
- One account's steps run one after the other, so two clicks do not collide.
- A stored failure of Stripe and a customer who was deleted there do not block the
  next try. A lost answer does not lead to a second purchase.
- If two subscriptions run all the same, the page's data says so (`twice`), for support.
- **Limits for an account:** 20 actions in ten minutes and 30 in a day. The windows are
  fixed, so twice as many can meet at their border.
- **Limits for all together:** ten calls a second and ten at the same time, of 25 a second
  that Stripe allows for one address. Events are not limited; 15 a
  second stay for them, and five when two full seconds meet. The count is in memory, so **one Durable Object must serve all accounts**:
  everything reaches it through `portalObject` in [`portal-storage.mjs`](portal-storage.mjs).
  Whoever divides the accounts among several objects must first move the count into a
  common place.
- `billingMessage` gives the text to show the customer when something did not work.

Card details, names and e-mail addresses stay with Stripe. Errors name no customer and
contain nothing of Stripe's answer. A live key with the sandbox mode, or the other way
round, is refused. Each plan can list older prices whose subscribers keep their access.

The portal's buttons for buying and for the customer page must pass the portal's
[same-page check](portal-http.mjs) (`ownPage`). The webhook gets a route of its own,
`POST /_stripe/webhook`, without that check: Stripe is no browser. Its signature
protects it. It answers 200 when Stripe's state is stored or when a genuine message is not
about a subscription, 400 when the message is not genuine or not readable, and 503 to be
called again. It needs the events `customer.subscription.created`, `.updated`,
`.deleted`, `invoice.paid`, `invoice.payment_failed`, `charge.refunded` and
`charge.dispute.funds_withdrawn`, with API version `2026-10-28.endive`.

## What it costs

Counted in Cloudflare's local runtime with 200 other customers stored, and held by
[`native-run.mjs`](native-run.mjs):

| Step | Rows read | Rows written | Calls to Stripe |
| --- | --- | --- | --- |
| Sign-in | 15 | 6 | 0 |
| Sign-in that also removes four expired sessions | 29 | 10 | 0 |
| Page view: session | 2 | 0 | 0 |
| Sign-out | 5 | 1 | 0 |
| Buy | 5 | 5 | 2 |
| Event that changes something | 4 | 1 | 1 |
| Event that changes nothing | 3 | 0 | 1 |
| Access, paid | 1 | 0 | 0 |
| Page view: billing | 1 | 0 | 0 |
| Access, once a day | 5 | 1 | 2 |

Several events for one payment that arrive together cost one or two questions, not one
each. A customer who has paid and uses remote control every day costs about 30 daily
checks a month and one renewal; one who does not use it costs only the renewal.
Somebody whose subscription is unpaid and who tries the whole day costs at most 34 checks
with two calls each, because each also asks for the newest paid invoice.

## Tested and not tested

`node --test cloud/customer/billing.test.mjs` uses a made-up Stripe that accepts only the
exact calls, forms and headers. Cloudflare's local runtime runs a purchase check on real
SQLite and sends a request with its own `fetch`.

On 24 December 2026 the code ran by hand
against the Stripe sandbox, last with its final version: purchase page, payment by API
with a test card, changes between month and year with and without an invoice, a one-off
invoice, a declined change of plan, partial and full refund, a refund whose event was lost, a dispute and an enquiry
of a bank. With versions of the same day: two plans clicked at once, and a customer
deleted at Stripe.

Not tested: a card typed into Stripe's page, an event sent by Stripe, a real renewal with
its draft hour, tax, live mode, and hosted Cloudflare.
