# S.T.A.R.

**Smart Tool to Assist Recreation**: a Discord bot that splits group food orders on game night.

1. Your Gmail forwards receipts to the bot's address on your domain, and the bot sends you a DM asking
   if each one was a group order.
2. If you say yes, it posts the items in your channel. Each price includes a share of fees, tax and tip, before any discounts.
3. People pick what they ordered. First-timers get a form asking for their Venmo username, which
   the bot checks and remembers.
4. After 45 seconds without changes, the bot sends each person one Venmo request for all their picks.

It starts in **test mode**, where no real Venmo requests are sent.

- [Setup](docs/setup.md): accounts, configuration and running it in Docker
- [Design](docs/design.md): how it works, and its limits

## Commands

| Command | Who | What it does |
|---------|-----|--------------|
| `/venmo <username>` | Anyone | Save or change your Venmo username |
| `/testorder` | Owner, test mode only | Try the whole flow with a made-up order |

From a terminal, `cargo run -- inbox` checks the connection to the receipt inbox, and
`cargo run -- parse receipt.html` shows how a saved receipt would be split. Add
`--gemini` to try the AI fallback instead of the script.

## Development

```sh
cargo fmt && cargo clippy --all-targets && cargo test
cd worker && npm install && npm run check && npm test
```

The original 2023 Python version is in the git history, up to commit `26c6367`.

Licensed under the [GPL v3](LICENSE).
