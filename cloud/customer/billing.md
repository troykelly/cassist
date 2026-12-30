# Subscription billing

Private code, not deployed. It sells one thing: remote control, by month or by year.
Local use never calls it. [`billing.mjs`](billing.mjs) keeps one row for each customer
who has pressed a buying button. It needs the portal's SQLite storage, a clock and
Stripe's address.

## Customer, login and Stripe

- **The key of a plan is our own random account**, `a_` and 22 characters. It is made once
  and never changes. Access and everything else that a customer has is kept under it.
- **A login only leads to it.** It is the digest of a sign-in at
  [Identity](../../docs/identity-contract.md#account-identity-and-authority) (`loginOf`).
  A row without a login keeps its plan; nobody can sign in to it.
- **One account, also after a crash.** Account and login are stored in one write before
  Stripe hears of the customer. The account is in Stripe's idempotency key. Stripe forgets
  a key after a day or more. If its answer was lost and the customer comes back only then,
  an empty second customer can stay at Stripe, with the same account. It has bought nothing.
- **At Stripe stand** the account, the login and its version (`metadata`), the
  subscription, its payments and an open payment page. No name or e-mail address comes
  from us. The login is a digest of a random value, but it is a lasting mark of a person:
  the privacy draft says that Stripe gets it. Whoever can change metadata at Stripe can
  hand an account to another login, so few may.

### When the database is lost or damaged

Not built. It must exist before the first sale. The design: the database is never set back,
because that would bring back ended sessions and old plans. A new, empty object is built
from Stripe, and the old one is closed for good. Until then a lost row means that its
customer is told that he has no plan.

## A customer who comes back with another login

Designed, not built. It must exist before the first sale. portal-review reads it first.
**Access to a mailbox is never enough to take over an account.**

### He still has the old login: he moves the plan himself

1. Signed in with the old login he presses "Move this plan to another account". He must
   **sign in at Identity again** first, so that nobody can do it at his open browser.
   - We ask for it with `prompt=login` and `max_age=0`. Both can be taken out of the address
     in the browser. So only the answer counts: `auth_time` must be there, be a whole
     number, not earlier than the start of this very request (rounded down to a second,
     less five seconds for clocks that differ) and not later than now plus five seconds.
     So a sign-in up to five seconds before the start counts as fresh.
     The library's own check does not fit: it counts 30 seconds back from now.
   - The purpose and the start are sealed in the login cookie. An ordinary sign-in never
     opens the page with the code, and this one never makes a new session.
   - It must be the same login as the session that asked. With another one no code is shown,
     and the session stays as it is.
2. He gets a random code of 128 bits: shown once, valid for ten minutes, for one use. A new
   code makes the earlier one useless. We store its digest. Beside it stands: "Only for your
   own other account. Whoever has this code gets your plan." It is a form value and never
   part of an address. Loading the page again shows no code.
3. From then on every page of the old login says "A code to move your plan was made at ..."
   with the button "Cancel this code". It works from any browser of that login.
4. He signs in with the new login and types the code. The page says what will move, and that
   the old login then has no plan any more. It also says: "You will see the homes that are
   linked to this plan, and at Stripe the card and address of the old account." He
   confirms. The page with the code tells the old login the same before.
5. **Here, then Stripe, then here.** First one write here: the code is used up, and "moving to
   login X, version n" stands in the row. From then on neither login can buy, manage or move.
   Cancelling the code is one write, too, so one of the two wins. Then at Stripe: the login is
   cleared at the emptied customer, set at the one with the plan, and the move is recorded at
   both customers (time, from, to as our own account numbers; the last ten are kept). Then the
   last write here: the login of the account is replaced, and all sessions and remote grants
   of the old login end. The next use or the alarm finishes what broke off.
6. If the new login already has an account with a plan or with linked homes, nothing moves
   and he is told why. An empty account is removed, but first its open payment page at Stripe
   is closed. Both accounts wait in the same queue as purchases, always in the same order.
7. The old login then sees "Your plan was moved at ...".

Wrong codes: five for a login in an hour.

### The old login is gone: nothing is taken over

The page "I already have a plan" leads through these steps in this order. The portal cannot
see by itself that a new login belongs to an old customer, so "Choose a plan" has a link to it.

1. **He ends the old plan** on Stripe's own page. Stripe sends a link to the address of the
   plan. If he does not know which address that is, the page says: look for a receipt from
   Stripe in your mail. He does this **before** he buys again: with two plans for one address
   Stripe opens the newer one. Nothing more is charged for the old plan.
2. **He buys a new plan** with the new login. It is a new account. His homes must be linked
   again from inside the home, which nobody can do with a mailbox.
3. **The rest of the old time is paid back** when he gives the invoice number of the old
   plan, and only if all of this is so at that moment, read from Stripe:
   - The old plan has been cancelled for the end of its time and still runs. Stripe does not
     say whether the owner or support did that; both count. A plan that is not cancelled,
     whose cancellation was taken back, or that is over already, is never touched. **Known
     and accepted:** somebody with the same card and the invoice number, such as in one
     family, can end the rest of a cancelled plan early. The money goes back to that card.
   - The invoice is the newest one that paid for time, and that time still runs.
   - The card that paid the new plan is the card that paid that invoice. Both payments have
     succeeded. A card that was only typed in, or is saved now, does not count. Stripe gives
     each card number a `fingerprint` that is the same for all customers of one Stripe
     account. The two are compared only on our side, and it is not stored.
   - The bank has no dispute on that payment.
4. **The old plan ends first, at once, and then the money goes back:** the whole rest, in
   whole days to the end that the paid lines name, never more than was paid less what has
   been given back. No part is paid back that leaves the access.
5. **Once only, and to the end.** Before Stripe is asked, a record is stored: subscription,
   payment and amount. After a failure in between the second try follows this record and does
   not ask point 3 again, because the old plan has ended by then. It has one key for each old
   subscription, and looks at Stripe first. Stripe's event about the ended subscription
   starts that second try, so nobody has to come back for it.
6. Stripe sends a refund only back to the card that paid, so a cheat gains no money.
7. The answer to a wrong number or another card is the same. Five tries a day for a login.

Limits of the fingerprint, from Stripe's documents: Apple Pay and Google Pay can give the
number of the device instead of the card's. A replaced card has another number, and other
ways to pay have no card. Then nothing is paid back by itself; the old plan simply runs out.
He is told so before he buys. If a purchase is ever refused, the page says why and what to do.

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
  win does not bring the subscription back. **Before the first sale** access must then come
  back by itself; an ended subscription cannot, so it must be held instead of ended.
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
- Two plans can only come about by hand at Stripe. If both renew, the page sends him to
  Stripe's page to cancel one. If a bill is open (`owed`), it gives no advice and no way to
  Stripe's page, and nothing can be bought.
- **He can end an unpaid plan here** (`end`), after a question that names plan and price. It
  touches only plans of ours without any paid time left, read from Stripe at that moment, and
  only those that he was shown. The open bill is made void first, then the plan ends at
  once, then Stripe is read again. The row notes it before the first step. If it breaks off,
  the immediate reply says "Cancellation not confirmed". The plan page then says
  "We are not certain yet". Both warn against payment or a card change. The next
  use or Stripe's own event finishes the check. Except for rate limits, an error
  replaces the previous choices with "Refresh plan status" so that stale choices
  cannot start a new purchase. A bill that is paid in part or being paid stops it before anything is
  done. Directly before a plan ends it is read once more, so one that he pays for meanwhile
  stays: a test pays at every single call. **A gap remains** between
  that reading and the end: a payment that goes through exactly there. **Before the first
  sale** our program must read once more after the end, and give such a payment back. Its calls do not count against our
  own limit for each second, which would break it off halfway. **Before the first sale:** the
  same with a draft bill has to be followed.
  **Known:** beside a paid plan of ours an unpaid one at a price that is not ours has no
  button here, so he cannot reach Stripe's page. Only somebody at Stripe can make such a plan.
- **Followed in the sandbox** on 24 December 2026, with a test clock:

  | What he does | What Stripe did |
  | --- | --- |
  | Cancels one of two unpaid plans at Stripe, then a new card | Both bills were paid. So the page never says this |
  | Ends two unpaid plans here, new card, one month on | Nothing more was charged |
  | Ends one unpaid plan here, new card, one month on | Nothing more was charged |
  | Ends the unpaid month beside a paid year, new card, one month on | Nothing more was charged; the year goes on |
  | Ends two unpaid plans here, and pays one of them meanwhile, at two moments | One payment; that plan stays with its access. The other one ended, or nothing had ended yet and he was shown the plans again |
  | New card after a declined renewal | Not charged at once: Stripe's next try came 1.8 days after the decline. One charge, then access |
  | New card after a declined change to a year | The card paid the year |
  | Takes a cancellation back | Nothing charged that day, the same date, one normal renewal |
  | Cancels for the end | Access to the end, no charge a month later |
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

## The page and its buttons

[`billing-http.mjs`](billing-http.mjs) answers `GET /billing` and the buttons
`POST /billing/buy`, `/billing/manage` and `/billing/refresh`.
[`pages.mjs`](pages.mjs) makes the pages: plain HTML without any script. The one style
sheet, [`static/portal.css`](static/portal.css), is a static file and needs no Worker.

- A button must come from our own page (`ownPage` in [`portal-http.mjs`](portal-http.mjs)).
- **A button counts only for the session that made its page.** A tab can stay open while
  somebody else signs in, in the same browser. Without this rule the purchase would go to
  the other account. Every form carries a one-way digest of its session. If it does not fit
  the cookie, the answer is "Please check your account. Nothing was changed or bought", before
  the session is looked up and before Stripe is asked. Nothing is stored for it. This is also
  so after a new sign-in with the same account.
- Signing out carries no such mark, so that it is never refused. An old tab can therefore
  end the session that is there now.
- A purchase that has begun is not stopped by a time limit or by signing out meanwhile. The
  same person pressed the button, and stopping halfway would be worse.
- Stripe's own pages stay open after signing out. A tab that is open there still belongs to
  the earlier account, and Cassist cannot close it.

The webhook gets a route of its own,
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
| Buy | 5 | 6 | 2 |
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

`node --test cloud/customer/billing.test.mjs cloud/customer/billing-http.test.mjs
cloud/customer/pages.test.mjs` uses a made-up Stripe that accepts only the
exact calls, forms and headers. Cloudflare's local runtime runs a purchase check on real
SQLite and sends a request with its own `fetch`.

On 24 December 2026 the code ran by hand
against the Stripe sandbox, last with its final version: purchase page, payment by API
with a test card, changes between month and year with and without an invoice, a one-off
invoice, a declined change of plan, partial and full refund, a refund whose event was lost, a dispute and an enquiry
of a bank. With versions of the same day: two plans clicked at once, and a customer
deleted at Stripe.

Not tested: the buttons in a real browser with a real sign-in, a card typed into Stripe's page, an event sent by Stripe, a real renewal with
its draft hour, tax, live mode, and hosted Cloudflare.
