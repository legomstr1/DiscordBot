# Setup

Copy `.env.example` to `.env` and fill it in as you go. Secrets live in `.env` and `data/`, and git
ignores both.

## 1. Discord

1. Create an application in the [developer portal](https://discord.com/developers/applications).
   On its **Bot** page, reset the token and put it in `DISCORD_TOKEN`. No privileged intents are needed.
2. Under **OAuth2 → URL Generator**, tick `bot` and `applications.commands`, then the permissions
   **View Channels**, **Send Messages** and **Embed Links**. Set **Integration Type** to **Guild
   Install**, then open the link to invite the bot.
3. In Discord, turn on **Settings → Developer → Developer Mode**. Right-click your server, the food
   channel and yourself to copy the IDs for `GUILD_ID`, `CHANNEL_ID` and `OWNER_ID`.

## 2. Receipt inbox

Receipts go to an address on your Cloudflare domain, such as `star@example.com`. These steps need
[Node.js](https://nodejs.org).

**If the domain already receives email**, look at its MX records under **DNS → Records** first:

- **They end in `mx.cloudflare.net`:** it already uses Email Routing. Skip step 1.
- **They name another provider:** stop here. Cloudflare can't route this domain's mail without
  replacing that provider, and its dashboard can't add only a subdomain. Don't change the records, or
  your email could stop arriving. Use a domain without email instead.

1. In the [Cloudflare dashboard](https://dash.cloudflare.com), go to **Compute → Email Service → Email
   Routing** and set it up for your domain.
2. Make a random token:

   ```sh
   node -e "console.log(require('crypto').randomBytes(32).toString('hex'))"
   ```

   Put `INBOX_TOKEN=<token>` in `.env`, and the same line in a new file, `worker/.dev.vars`.
3. Deploy the Worker. The first command signs you in to Cloudflare:

   ```sh
   cd worker
   npm install
   npx wrangler login
   npx wrangler deploy --secrets-file .dev.vars
   ```

   Put the `https://star-inbox.….workers.dev` address it prints in `INBOX_URL`.
4. Back in **Email Routing**, add a routing rule that sends your chosen address to the `star-inbox`
   Worker.
5. From the project folder, check the connection:

   ```sh
   cargo run -- inbox
   ```

## 3. Gemini (optional)

Create a key in [Google AI Studio](https://aistudio.google.com/apikey) and put it in
`GEMINI_API_KEY`. Without one, the bot tells you when it can't read a receipt.

## 4. Try it in test mode

Run `cargo run`, then use `/testorder` in your server. Also save a real GrubHub receipt as HTML and
check that it splits correctly:

```sh
cargo run -- parse receipt.html
```

## 5. Forward your receipts

Do this while the bot is running, because it sends you Gmail's confirmation link in a DM.

1. In Gmail on a computer, go to **Settings → See all settings → Forwarding and POP/IMAP → Add a
   forwarding address** and enter the bot's address. Within a minute or so, the bot DMs you the
   confirmation email. Open the first link in it and confirm.
2. Leave **Disable forwarding** selected, so that only the filter below forwards mail.
3. Create a filter with this in **From**, then choose **Forward it to** and the bot's address:

   ```text
   orders@eat.grubhub.com OR orders@doordash.com
   ```

To add another delivery service, add its address to this filter and to `SENDERS` in
`worker/wrangler.jsonc`, then deploy the Worker again.

Filters only forward new mail. To forward receipts by hand too, such as an old one as a test, let the
Worker accept your own address. This stores it as a secret, so it stays out of the repo:

```sh
cd worker
npx wrangler secret put OWNER_EMAIL
```

## 6. Venmo

The bot needs an access token for your account. If you have one from the 2023 version, try that
first. Otherwise, the unofficial Python library can create one. Run this yourself; it asks for your
Venmo password and a texted code:

```sh
pip install venmo-api
python -c "from getpass import getpass; from venmo_api import Client; Client.get_access_token(username=input('Venmo email: '), password=getpass())"
```

Put the token in `VENMO_ACCESS_TOKEN`. Anyone who has it can use your Venmo account, including to send
money, so keep it private.

Test mode with a token set still checks usernames with Venmo, but sends no requests. When you're
ready, set `VENMO_DRY_RUN=false` and make the first real order a small one.

## 7. Home server

Copy the repo, `.env` and `data/` to the server. The container runs as user 1000, which must be able
to write to `data/`.

```sh
docker compose up -d --build
docker compose logs -f
```

Run only one copy at a time, and back up `data/`.
