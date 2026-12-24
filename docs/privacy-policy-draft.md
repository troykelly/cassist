# Cassist Privacy Policy

**Working draft — not a live policy or a Google Play declaration.** This English
text describes the local controller design at the reviewed source revision,
not the behavior of a released app. The [evidence and release checklist](play-privacy-evidence.md)
explains what must be verified before these statements can be published.

**Effective date:** Not set.

**Who is responsible:** Aperim Pty Ltd operates Cassist and is the controller
for the personal information it processes in providing Cassist.

**Privacy contact:** Not yet verified. A working contact for privacy questions
and requests must be listed in the published policy.

## Local control

You do not need a Cassist account or subscription for local control. The
controller uses the engine address, the security information from pairing, and
a local access credential to connect to the Cassist engine you choose. It uses
session and playback status, queue information, and the library details you
request to show information and to send commands you choose. The reviewed
controller code holds its connection and current view data in memory and
establishes an encrypted connection to the paired engine before it sends the
access credential.

Information sent to the engine leaves your phone over your local network. The
reviewed controller code does not send that local traffic to Cassist cloud
services. Your engine can contact media services you configure to provide
content and library information. The controller does not send those services
your provider credentials. Playback does not pass through Cassist cloud
services.

## Simulated player

This part was added after the reviewed source revision that the rest of this text describes.

People without a player can try the app with a simulated one. It shows made-up folders and
tracks, and makes no sound. It needs no account, player, network or permission. It stores nothing,
sends nothing, and shares no data with a real connection.

## Sign-in, remote features, payments, and diagnostics

The reviewed controller code does not offer cloud sign-in, paid remote access,
subscription purchases, or diagnostics upload. These features are not described
here as available. Signing in, registering an engine, and opting in to
optional diagnostics are separate choices in the Cassist design. Registration
and diagnostics default to off.

Before any of those features is offered, this policy must describe the data
involved, who receives it, why it is used, how it is protected, how long it is
kept, and how users can control or delete it. Remote browsing, if offered, must
explain its processing of selected library information and protected artwork
separately from local control and playback.

## Data retention, deletion, and your choices

**Not complete for publication.** The reviewed local controller does not
implement persistent credential storage or an account deletion workflow. Clearing
a controller view, revoking local access, deleting an account, and canceling a
subscription are different actions. Do not assume that one removes records on
another device, from a media service, or from a billing system.

The public policy must explain the retention periods or criteria for each kind
of information Aperim Pty Ltd keeps, how users can request access, correction or
deletion where applicable, and which records may have to be retained and why.
For the planned sign-in to the customer portal the design is: the record of a sign-in
holds an identifier of the account and no name or e-mail address. It ends after one day at
most, or at once when the person signs out, and is deleted within one more day.
For a customer with a plan, Stripe also gets a random number for the customer and a
one-way digest of that identifier, so that the plan can be found again.
It must identify the verified request channel and the applicable deletion paths.
This draft does not provide those paths or state that deletion is available.
