# Design

```mermaid
flowchart TD
    delivery[Delivery service emails a receipt] --> gmail[Your Gmail filter forwards it]
    gmail --> worker[Cloudflare Worker checks the sender and stores it]
    subgraph bot [Bot on the home server]
        collect[Collect every minute] --> script{Script can read it?}
        script -- yes --> split[Split the total]
        script -- no --> gemini[Ask Gemini] --> split
        claims[Claims saved in SQLite] --> wait[Wait 45 s after the last change]
        wait --> send[One request per person]
    end
    worker --> collect
    split --> ask{You approve in a DM?}
    ask -- no --> ignored[Ignored]
    ask -- yes --> menus[Friends pick items in the channel]
    menus -- name known --> claims
    menus -- first time --> form[Venmo username form] --> claims
    send --> venmo[Venmo]
```

| File | Job |
|------|-----|
| `src/receipt.rs` | Reads GrubHub emails, and prepares redacted text for Gemini |
| `src/gemini.rs` | Reads receipts the script can't |
| `src/order.rs` | Checks the numbers and splits the total |
| `src/store.rs` | SQLite: orders, claims and Venmo usernames |
| `worker/` | Cloudflare Worker that receives receipts and holds them |
| `src/inbox.rs` | Collects receipts from the Worker |
| `src/venmo.rs` | Username lookup and payment requests |
| `src/bot.rs` | Discord messages, menus and forms, and the two background loops |

## The receipt inbox

The bot has no access to your Gmail. Your Gmail forwards receipts to an address on your domain, where
a Cloudflare Worker stores them. The bot asks for new ones every minute and deletes each one once it's
handled. The bot always makes the connection, so the home server needs no open ports. Anything left
uncollected is deleted after 7 days or more, when the next email arrives.

The Worker refuses mail unless the From address is on its list (`SENDERS` in `worker/wrangler.jsonc`)
or is your own (the `OWNER_EMAIL` secret, if set).
A From address can be forged, so the bot also checks Cloudflare's DMARC result and puts a warning in
your DM if the sender isn't confirmed. Nothing is posted or charged until you approve the order.

If something fails, the receipt stays in the inbox:

- **An outage** (Gemini, Discord or the database): you get a DM after three tries, and the bot keeps
  trying, slowing to once an hour.
- **A receipt it can't read:** after three tries it DMs you, and deletes the receipt once the DM is
  delivered.

GrubHub puts a full receipt in two emails that shouldn't be split. For a **cancellation**, the bot only
DMs you. It skips the email for a **scheduled** order, because the same receipt comes again once the
restaurant confirms.

Each receipt makes only one order, even if the bot restarts partway and asks you about it twice.

## Splitting

Each item's share is `full total × price ÷ subtotal`, so fees, tax and tip are all spread by price.
The full total is what was charged plus any discounts, such as promo codes, so discounts stay with
whoever placed the order. Fees that were waived or reduced count only for what was actually charged.
Amounts are whole cents, and the shares always add up to exactly the full total. An item with quantity 2
can be claimed by two people.

A receipt is refused unless its items add up to its subtotal. That catches most misreadings, whether
by the script or by Gemini, and you see the result before it's posted.

## Gemini is a fallback

The script runs first and is free. Gemini is called only if the script fails and `GEMINI_API_KEY` is
set. Google uses free-tier content to improve its products, so the bot sends only the priced part of
the email, with addresses, phone numbers and links removed. That filter is best effort.

## Never charging twice

Claims are saved with a send time, so they survive a restart. They're marked `sending` before Venmo
is contacted:

- **Accepted:** marked `sent`.
- **Clearly refused:** the items are released, and both people are told.
- **Unclear** (a timeout, a Venmo server error, or a crash partway): marked `unknown`. The bot never
  retries these and asks the owner to check Venmo.

Orders created in test mode stay in test mode, even after the bot goes live.

Requests go out one at a time, and a normal shutdown waits for the current one to finish. After a
crash, the bot DMs you who the interrupted request was for and how much it was.

## Known limits

- An order can have at most 50 items, so its post fits in one Discord message.
- Venmo has no public API for this. The bot copies the calls made by the unofficial
  [`venmo-api`](https://github.com/mmohades/Venmo) library, which could stop working at any time.
- The GrubHub layout comes from the 2023 parser. The test receipt is hand-written, not a real email.
- Other delivery services have no script, so they always need Gemini.
- Each item has one owner. There's no way to split a shared dish yet.
- The bot can't tell whether a Venmo username belongs to the person who typed it.
