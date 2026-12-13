# Setup

Copy `.env.example` to `.env` and fill it in as you go. Secrets live in `.env` and `data/`, and git
ignores both.

## 1. Discord

1. Create an application in the [developer portal](https://discord.com/developers/applications).
   On its **Bot** page, reset the token and put it in `DISCORD_TOKEN`. No privileged intents are needed.
2. Under **OAuth2 → URL Generator**, tick `bot` and `applications.commands`, then the permissions
   **View Channels**, **Send Messages** and **Embed Links**. Open the link to invite the bot.
3. In Discord, turn on **Settings → Advanced → Developer Mode**. Right-click your server, the food
   channel and yourself to copy the IDs for `GUILD_ID`, `CHANNEL_ID` and `OWNER_ID`.

## 2. Gmail

1. In the [Google Cloud console](https://console.cloud.google.com), create a project and enable the
   **Gmail API**.
2. Set up the OAuth consent screen as **External**, then publish it to **Production**. While it's in
   *Testing*, Google ends the sign-in every 7 days. You'll see an "unverified app" warning, which is
   expected for an app only you use.
3. Create an OAuth client of type **Desktop app** and save its JSON as `data/credentials.json`.
4. On a computer with a browser, run the command below and sign in. It creates `data/gmail_token.json`.

   ```sh
   cargo run -- gmail-auth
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

## 5. Venmo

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

## 6. Home server

Copy the repo, `.env` and `data/` to the server. The container runs as user 1000, which must be able
to write to `data/`.

```sh
docker compose up -d --build
docker compose logs -f
```
