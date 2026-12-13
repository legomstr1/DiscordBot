# Design

| File | Job |
|------|-----|
| `src/receipt.rs` | Reads GrubHub emails, and prepares redacted text for Gemini |
| `src/gemini.rs` | Reads receipts the script can't |
| `src/order.rs` | Checks the numbers and splits the total |
| `src/store.rs` | SQLite: orders, claims and Venmo usernames |
| `src/gmail.rs` | Read-only Gmail access and sign-in |
| `src/venmo.rs` | Username lookup and payment requests |
| `src/bot.rs` | Discord messages, menus and forms, and the two background loops |

## Splitting

Each item's share is `total × price ÷ subtotal`, so fees, tax, tip and discounts are all spread by
price. Amounts are whole cents, and the shares always add up to exactly the total. An item with
quantity 2 can be claimed by two people.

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

## Known limits

- Venmo has no public API for this. The bot copies the calls made by the unofficial
  [`venmo-api`](https://github.com/mmohades/Venmo) library, which could stop working at any time.
- The GrubHub layout comes from the 2023 parser. The test receipt is hand-written, not a real email.
- Other delivery services have no script, so they always need Gemini.
- Each item has one owner. There's no way to split a shared dish yet.
- The bot can't tell whether a Venmo username belongs to the person who typed it.
