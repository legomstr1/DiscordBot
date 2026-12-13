//! The Discord side: asking whether an order was shared, letting people claim items, collecting
//! Venmo usernames, and sending the requests.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use poise::serenity_prelude as serenity;
use serenity::{
    ActionRowComponent, ButtonStyle, ChannelId, ComponentInteraction, ComponentInteractionDataKind,
    CreateActionRow, CreateButton, CreateEmbed, CreateInputText, CreateInteractionResponse,
    CreateInteractionResponseFollowup, CreateInteractionResponseMessage, CreateMessage,
    CreateModal, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption,
    EditInteractionResponse, EditMessage, FullEvent, GuildId, InputTextStyle, Interaction,
    MessageId, ModalInteraction, UserId,
};
use tracing::{error, info, warn};

use crate::{
    config::Config,
    gemini,
    gmail::{Email, Gmail},
    order::{Receipt, Unit, dollars},
    receipt,
    store::{Batch, Store, StoredUnit, VenmoUser},
    venmo::{RequestError, Venmo, clean_username},
};

const MAIL_INTERVAL: Duration = Duration::from_secs(60);
const SEND_INTERVAL: Duration = Duration::from_secs(5);
/// Discord allows 25 options per menu and 5 menus per message.
const MENU_SIZE: usize = 25;
const MAX_UNITS: usize = MENU_SIZE * 5;
const SORRY: &str = "Something went wrong. Please try again.";

struct Claim {
    order_id: i64,
    menu: usize,
    picked: Vec<i64>,
}

pub struct App {
    cfg: Config,
    store: Store,
    gmail: Gmail,
    venmo: Option<Venmo>,
    http: reqwest::Client,
    /// Choices made by people we're still asking for a Venmo username.
    waiting: Mutex<HashMap<UserId, Claim>>,
}

type Context<'a> = poise::Context<'a, Arc<App>, anyhow::Error>;

pub async fn run(cfg: Config, http: reqwest::Client) -> Result<()> {
    std::fs::create_dir_all(&cfg.data_dir)?;
    let app = Arc::new(App {
        store: Store::open(&cfg.data_dir.join("bot.db"))?,
        gmail: Gmail::new(http.clone(), &cfg.data_dir, &cfg.receipt_senders)?,
        venmo: cfg
            .venmo_token
            .as_deref()
            .map(|t| Venmo::new(http.clone(), t)),
        waiting: Mutex::default(),
        http,
        cfg,
    });
    let token = app.cfg.discord_token.clone();
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![venmo(), testorder()],
            event_handler: |fw, event| Box::pin(on_event(fw, event)),
            ..Default::default()
        })
        .setup(move |ctx, ready, fw| {
            Box::pin(async move {
                let guild = GuildId::new(app.cfg.guild_id);
                poise::builtins::register_in_guild(ctx, &fw.options().commands, guild).await?;
                info!(
                    "signed in as {} (dry run: {})",
                    ready.user.name, app.cfg.dry_run
                );
                let interrupted = app.store.recover_interrupted()?;
                if !interrupted.is_empty() {
                    let names: Vec<_> = interrupted.iter().map(|u| u.name.as_str()).collect();
                    let text = format!(
                        "I was stopped while sending Venmo requests for: {}. Check Venmo to see \
                         whether they went out; I won't resend them.",
                        names.join(", ")
                    );
                    app.tell_owner(ctx, &text).await;
                }
                tokio::spawn(mail_loop(app.clone(), ctx.clone()));
                tokio::spawn(send_loop(app.clone(), ctx.clone()));
                Ok(app)
            })
        })
        .build();
    // Slash commands, buttons and menus need no gateway intents.
    let mut client = serenity::Client::builder(token, serenity::GatewayIntents::empty())
        .framework(framework)
        .await?;
    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        shards.shutdown_all().await;
    });
    client.start().await?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Shorten to Discord's length limits.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max - 1).chain(['…']).collect()
}

// ---------------------------------------------------------------- slash commands

/// Save or change the Venmo username your requests go to
#[poise::command(slash_command, ephemeral)]
async fn venmo(
    ctx: Context<'_>,
    #[description = "Your Venmo username"] username: String,
) -> Result<()> {
    ctx.defer_ephemeral().await?;
    let reply = match ctx.data().link_venmo(ctx.author().id, &username).await {
        Ok(v) => format!("Saved. Your requests will go to **@{}**.", v.username),
        Err(e) => e.to_string(),
    };
    ctx.say(reply).await?;
    Ok(())
}

/// Post a made-up order to try the bot (owner only, dry run only)
#[poise::command(slash_command, ephemeral)]
async fn testorder(ctx: Context<'_>) -> Result<()> {
    let app = ctx.data();
    if ctx.author().id != app.owner() || !app.cfg.dry_run {
        ctx.say("Only the bot's owner can do this, and only with VENMO_DRY_RUN on.")
            .await?;
        return Ok(());
    }
    ctx.defer_ephemeral().await?;
    let receipt = receipt::parse_grubhub(include_str!("../tests/fixtures/grubhub_synthetic.html"))?;
    let units = receipt.units()?;
    app.ask_owner(ctx.serenity_context(), "Test order", &receipt, &units, "")
        .await?;
    ctx.say("I sent you a DM about a test order.").await?;
    Ok(())
}

// ---------------------------------------------------------------- buttons, menus and forms

async fn on_event(
    fw: poise::FrameworkContext<'_, Arc<App>, anyhow::Error>,
    event: &FullEvent,
) -> Result<()> {
    let (app, ctx) = (fw.user_data, fw.serenity_context);
    let FullEvent::InteractionCreate { interaction } = event else {
        return Ok(());
    };
    let followup = CreateInteractionResponseFollowup::new()
        .ephemeral(true)
        .content(SORRY);
    match interaction {
        Interaction::Component(i) => {
            if let Err(e) = app.on_component(ctx, i).await {
                error!("button or menu failed: {e:#}");
                // Only one of these works, depending on whether we had already responded.
                if i.create_response(ctx, private(SORRY)).await.is_err() {
                    let _ = i.create_followup(ctx, followup).await;
                }
            }
        }
        Interaction::Modal(m) => {
            if let Err(e) = app.on_username_form(ctx, m).await {
                error!("username form failed: {e:#}");
                let _ = m.create_followup(ctx, followup).await;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A reply only the person who clicked can see.
fn private(text: impl Into<String>) -> CreateInteractionResponse {
    CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .ephemeral(true)
            .content(text),
    )
}

impl App {
    fn owner(&self) -> UserId {
        UserId::new(self.cfg.owner_id)
    }

    async fn on_component(&self, ctx: &serenity::Context, i: &ComponentInteraction) -> Result<()> {
        match i.data.custom_id.split(':').collect::<Vec<_>>()[..] {
            ["group", answer, order] => {
                self.on_group_answer(ctx, i, answer == "yes", order.parse()?)
                    .await
            }
            ["claim", order, menu] => {
                let ComponentInteractionDataKind::StringSelect { values } = &i.data.kind else {
                    return Ok(());
                };
                let claim = Claim {
                    order_id: order.parse()?,
                    menu: menu.parse()?,
                    picked: values.iter().filter_map(|v| v.parse().ok()).collect(),
                };
                self.on_claim(ctx, i, claim).await
            }
            _ => Ok(()),
        }
    }

    async fn on_group_answer(
        &self,
        ctx: &serenity::Context,
        i: &ComponentInteraction,
        shared: bool,
        order_id: i64,
    ) -> Result<()> {
        if i.user.id != self.owner() {
            return Ok(());
        }
        i.create_response(ctx, CreateInteractionResponse::Acknowledge)
            .await?;
        let say = |text: &str| CreateInteractionResponseFollowup::new().content(text);
        let status = if shared { "posted" } else { "declined" };
        let reply = if !self.store.advance(order_id, "asked", status)? {
            "That order was already answered."
        } else if !shared {
            "Okay, I'll ignore that one."
        } else if let Err(e) = self.post_order(ctx, order_id).await {
            error!("posting order {order_id} failed: {e:#}");
            self.store.advance(order_id, "posted", "asked")?;
            let text = "I couldn't post in the channel. Check my permissions there, then press \
                        the button again.";
            i.create_followup(ctx, say(text)).await?;
            return Ok(());
        } else {
            "Posted. Claim your own items too, so nobody else does; you won't be charged."
        };
        let no_buttons = EditInteractionResponse::new().components(vec![]);
        i.edit_response(ctx, no_buttons).await?;
        i.create_followup(ctx, say(reply)).await?;
        Ok(())
    }

    async fn on_claim(
        &self,
        ctx: &serenity::Context,
        i: &ComponentInteraction,
        claim: Claim,
    ) -> Result<()> {
        let needs_username = !claim.picked.is_empty()
            && i.user.id != self.owner()
            && !self.can_request_from(i.user.id, claim.order_id)?;
        if needs_username {
            self.waiting.lock().unwrap().insert(i.user.id, claim);
            let input =
                CreateInputText::new(InputTextStyle::Short, "Your Venmo username", "username")
                    .placeholder("without the @")
                    .max_length(41);
            let form = CreateModal::new("venmo", "Where should your request go?")
                .components(vec![CreateActionRow::InputText(input)]);
            i.create_response(ctx, CreateInteractionResponse::Modal(form))
                .await?;
            return Ok(());
        }
        let reply = self.claim(i.user.id, &claim)?;
        i.create_response(ctx, private(reply)).await?;
        self.refresh(ctx, claim.order_id).await;
        Ok(())
    }

    /// Someone filled in the username form that a claim opened: save it, then make the claim.
    async fn on_username_form(&self, ctx: &serenity::Context, m: &ModalInteraction) -> Result<()> {
        if m.data.custom_id != "venmo" {
            return Ok(());
        }
        m.defer_ephemeral(ctx).await?;
        let typed = m
            .data
            .components
            .iter()
            .flat_map(|row| &row.components)
            .find_map(|c| match c {
                ActionRowComponent::InputText(t) => t.value.as_deref(),
                _ => None,
            })
            .unwrap_or_default();
        let mut claimed_order = None;
        let reply = match self.link_venmo(m.user.id, typed).await {
            Err(e) => format!("{e} Use `/venmo` to set it, then pick your items again."),
            Ok(v) => {
                let saved = format!("Saved **@{}** for next time.", v.username);
                let claim = self.waiting.lock().unwrap().remove(&m.user.id);
                match claim {
                    Some(claim) => {
                        claimed_order = Some(claim.order_id);
                        format!("{saved} {}", self.claim(m.user.id, &claim)?)
                    }
                    None => format!("{saved} Now pick your items again."),
                }
            }
        };
        let followup = CreateInteractionResponseFollowup::new()
            .ephemeral(true)
            .content(reply);
        m.create_followup(ctx, followup).await?;
        if let Some(order_id) = claimed_order {
            self.refresh(ctx, order_id).await;
        }
        Ok(())
    }

    /// No real requests for this order: the bot is in test mode, or was when the order arrived.
    fn is_dry_run(&self, order_id: i64) -> Result<bool> {
        Ok(self.cfg.dry_run || self.store.order(order_id)?.dry_run)
    }

    /// Whether we have a usable Venmo account for this person. Names saved without a Venmo token
    /// were never checked, so they don't count once requests are real.
    fn can_request_from(&self, user: UserId, order_id: i64) -> Result<bool> {
        let dry_run = self.is_dry_run(order_id)?;
        let saved = self.store.venmo_user(user.get())?;
        Ok(saved.is_some_and(|v| dry_run || v.venmo_id.is_some()))
    }

    /// Check a username with Venmo and remember it. Errors are worded for the user.
    async fn link_venmo(&self, user: UserId, typed: &str) -> Result<VenmoUser> {
        let name = clean_username(typed)
            .ok_or_else(|| anyhow!("That doesn't look like a Venmo username."))?;
        let found = match &self.venmo {
            Some(api) => api
                .find(&name)
                .await
                .map_err(|e| {
                    warn!("Venmo lookup failed: {e:#}");
                    anyhow!("I couldn't reach Venmo to check that name.")
                })?
                .ok_or_else(|| anyhow!("I couldn't find **@{name}** on Venmo."))?,
            None => VenmoUser {
                username: name,
                venmo_id: None,
            },
        };
        self.store.save_venmo_user(user.get(), &found)?;
        Ok(found)
    }

    fn claim(&self, user: UserId, claim: &Claim) -> Result<String> {
        let units = self.store.units(claim.order_id)?;
        let menu = units
            .chunks(MENU_SIZE)
            .nth(claim.menu)
            .context("no such menu")?;
        let offered: Vec<i64> = menu.iter().map(|u| u.id).collect();
        let due = now() + self.cfg.claim_delay_secs;
        let taken = self
            .store
            .claim(claim.order_id, &offered, &claim.picked, user.get(), due)?;

        let units = self.store.units(claim.order_id)?;
        let mine: Vec<_> = units
            .iter()
            .filter(|u| u.state == "pending" && u.user_id == Some(user.get()))
            .collect();
        let mut reply = if mine.is_empty() {
            "You have nothing waiting to be requested.".to_owned()
        } else {
            let names: Vec<_> = mine.iter().map(|u| u.name.as_str()).collect();
            let next = if user == self.owner() {
                "No request needed, since you paid.".to_owned()
            } else {
                let total = dollars(mine.iter().map(|u| u.owed).sum());
                format!(
                    "I'll send one Venmo request for **{total}** <t:{due}:R>. \
                     Change your picks before then to update it."
                )
            };
            format!("Yours: {}. {next}", names.join(", "))
        };
        if !taken.is_empty() {
            reply += &format!("\nAlready claimed by someone else: {}.", taken.join(", "));
        }
        Ok(clip(&reply, 1800))
    }

    // ------------------------------------------------------------ messages

    async fn dm(&self, ctx: &serenity::Context, user: UserId, text: &str) {
        let message = CreateMessage::new().content(clip(text, 1900));
        if let Err(e) = user.direct_message(ctx, message).await {
            warn!("couldn't DM {user}: {e}");
        }
    }

    async fn tell_owner(&self, ctx: &serenity::Context, text: &str) {
        self.dm(ctx, self.owner(), text).await;
    }

    /// Show the owner what was read from a receipt and ask whether to split it.
    async fn ask_owner(
        &self,
        ctx: &serenity::Context,
        title: &str,
        receipt: &Receipt,
        units: &[Unit],
        warning: &str,
    ) -> Result<()> {
        ensure!(
            units.len() <= MAX_UNITS,
            "it has more than {MAX_UNITS} items"
        );
        let id = self
            .store
            .add_order(title, receipt, units, self.cfg.dry_run)?;
        let items: Vec<_> = units
            .iter()
            .map(|u| format!("• {}: {}", u.name, dollars(u.owed)))
            .collect();
        let description = format!(
            "{warning}Total {}. Each item's share, including fees, tax and tip:\n{}",
            dollars(receipt.total),
            items.join("\n")
        );
        let embed = CreateEmbed::new()
            .title(clip(title, 250))
            .description(clip(&description, 4000));
        let buttons = CreateActionRow::Buttons(vec![
            CreateButton::new(format!("group:yes:{id}"))
                .label("Yes, split it")
                .style(ButtonStyle::Success),
            CreateButton::new(format!("group:no:{id}"))
                .label("No")
                .style(ButtonStyle::Secondary),
        ]);
        let message = CreateMessage::new()
            .content("Was this a group order?")
            .embed(embed)
            .components(vec![buttons]);
        self.owner().direct_message(ctx, message).await?;
        Ok(())
    }

    fn order_embed(&self, order_id: i64) -> Result<CreateEmbed> {
        let order = self.store.order(order_id)?;
        let units = self.store.units(order_id)?;
        let lines: Vec<_> = units
            .iter()
            .map(|u| unit_line(u, self.cfg.owner_id))
            .collect();
        let intro = if self.cfg.dry_run || order.dry_run {
            "**Test mode: no real requests.**\n"
        } else {
            ""
        };
        let description = format!(
            "{intro}Pick what you ordered below. Prices include a share of fees, tax and tip \
             ({} total).\n\n{}",
            dollars(order.total),
            lines.join("\n")
        );
        Ok(CreateEmbed::new()
            .title(clip(&order.title, 250))
            .description(clip(&description, 4000)))
    }

    async fn post_order(&self, ctx: &serenity::Context, order_id: i64) -> Result<()> {
        let units = self.store.units(order_id)?;
        let menus = units.chunks(MENU_SIZE).enumerate().map(|(n, chunk)| {
            let options = chunk.iter().map(menu_option).collect();
            let menu = CreateSelectMenu::new(
                format!("claim:{order_id}:{n}"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("What did you order?")
            .min_values(0)
            .max_values(chunk.len() as u8);
            CreateActionRow::SelectMenu(menu)
        });
        let message = CreateMessage::new()
            .embed(self.order_embed(order_id)?)
            .components(menus.collect());
        let sent = ChannelId::new(self.cfg.channel_id)
            .send_message(ctx, message)
            .await?;
        self.store.set_message(order_id, sent.id.get())
    }

    /// Update the channel post to show who has claimed what.
    async fn refresh(&self, ctx: &serenity::Context, order_id: i64) {
        let result = async {
            if let Some(id) = self.store.order(order_id)?.message_id {
                let edit = EditMessage::new().embed(self.order_embed(order_id)?);
                ChannelId::new(self.cfg.channel_id)
                    .edit_message(ctx, MessageId::new(id), edit)
                    .await?;
            }
            anyhow::Ok(())
        };
        if let Err(e) = result.await {
            warn!("couldn't update the post for order {order_id}: {e:#}");
        }
    }

    // ------------------------------------------------------------ receipts

    /// Read a receipt with the script, falling back to Gemini. Includes a warning if AI was used.
    async fn read_receipt(&self, email: &Email) -> Result<(Receipt, Vec<Unit>, &'static str)> {
        let scripted = receipt::parse_grubhub(&email.html).and_then(|r| Ok((r.units()?, r)));
        let reason = match scripted {
            Ok((units, receipt)) => return Ok((receipt, units, "")),
            Err(e) => e,
        };
        let Some(cfg) = &self.cfg.gemini else {
            return Err(reason.context("my script couldn't read it, and Gemini isn't set up"));
        };
        info!("script couldn't read the receipt ({reason:#}); asking Gemini");
        let text = receipt::redacted_text(&email.html);
        let receipt = gemini::extract(&self.http, cfg, &text).await?;
        let units = receipt.units().context("Gemini's numbers don't add up")?;
        let warning = "⚠️ Read by Gemini, so check it against your receipt.\n";
        Ok((receipt, units, warning))
    }

    async fn check_mail(
        &self,
        ctx: &serenity::Context,
        attempts: &mut HashMap<String, u32>,
    ) -> Result<()> {
        for id in self.gmail.recent().await? {
            if self.store.is_seen(&id)? {
                continue;
            }
            let email = self.gmail.fetch(&id).await?;
            if receipt::looks_like_receipt(&email.html) {
                let outcome = async {
                    let (receipt, units, warning) = self.read_receipt(&email).await?;
                    self.ask_owner(ctx, &email.subject, &receipt, &units, warning)
                        .await
                };
                if let Err(e) = outcome.await {
                    warn!("receipt from {} failed: {e:#}", email.from);
                    // Outages pass, so try a few times before giving up.
                    let tries = attempts.entry(id.clone()).or_default();
                    *tries += 1;
                    if *tries < 3 {
                        continue;
                    }
                    let text = format!("I couldn't read the receipt \"{}\": {e:#}", email.subject);
                    self.tell_owner(ctx, &text).await;
                }
            }
            attempts.remove(&id);
            self.store.mark_seen(&id)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ requests

    async fn send_batch(&self, ctx: &serenity::Context, batch: &Batch) -> Result<()> {
        let user = UserId::new(batch.user_id);
        if user == self.owner() || batch.total() == 0 {
            return self.store.finish(batch, "sent");
        }
        let (items, amount) = (batch.names(), dollars(batch.total()));
        let dry_run = self.is_dry_run(batch.order_id)?;
        let result = if dry_run {
            info!("dry run: would request {amount} from {user} for {items}");
            Ok(())
        } else {
            let saved = self.store.venmo_user(batch.user_id);
            match (&self.venmo, saved.ok().flatten().and_then(|v| v.venmo_id)) {
                (Some(api), Some(id)) => {
                    let note = clip(&format!("Food: {items}"), 250);
                    api.request(&id, batch.total(), &note).await
                }
                _ => Err(RequestError::Rejected("no Venmo username on file".into())),
            }
        };
        let (state, to_user, to_owner) = match result {
            Ok(()) => {
                let text = if dry_run {
                    format!("Test mode: I would have requested {amount} for {items}.")
                } else {
                    format!("I sent you a Venmo request for {amount}: {items}.")
                };
                ("sent", text, None)
            }
            Err(RequestError::Rejected(why)) => (
                "open",
                format!(
                    "Your Venmo request for {items} failed, so I released those items. \
                     Check your name with `/venmo`, then pick them again."
                ),
                Some(format!(
                    "Venmo rejected a {amount} request to {} for {items}: {why}",
                    mention(batch.user_id)
                )),
            ),
            Err(RequestError::Unknown(why)) => (
                "unknown",
                format!(
                    "I'm not sure your Venmo request for {items} ({amount}) went through. \
                     {} will check.",
                    mention(self.cfg.owner_id)
                ),
                Some(format!(
                    "Check Venmo: a {amount} request to {} for {items} may or may not have gone \
                     out ({why}). I won't retry it.",
                    mention(batch.user_id)
                )),
            ),
        };
        // Record first: if this fails, the units stay `sending` and are never sent again.
        self.store.finish(batch, state)?;
        self.dm(ctx, user, &to_user).await;
        if let Some(text) = to_owner {
            self.tell_owner(ctx, &text).await;
        }
        Ok(())
    }
}

fn mention(id: u64) -> String {
    format!("<@{id}>")
}

fn menu_option(u: &StoredUnit) -> CreateSelectMenuOption {
    let label = format!("{} – {}", clip(&u.name, 80), dollars(u.owed));
    let option = CreateSelectMenuOption::new(label, u.id.to_string());
    if u.detail.is_empty() {
        option
    } else {
        option.description(clip(&u.detail, 100))
    }
}

fn unit_line(u: &StoredUnit, owner: u64) -> String {
    let who = u.user_id.map(mention).unwrap_or_default();
    let status = match u.state.as_str() {
        "open" => String::new(),
        "pending" | "sending" => format!(" – ⏳ {who}"),
        "sent" if u.user_id == Some(owner) => format!(" – ✅ {who}"),
        "sent" => format!(" – ✅ {who} requested"),
        _ => format!(" – ⚠️ {who} needs checking"),
    };
    format!("• **{}** {}{status}", u.name, dollars(u.owed))
}

async fn mail_loop(app: Arc<App>, ctx: serenity::Context) {
    let mut attempts = HashMap::new();
    let mut failures = 0;
    let mut tick = tokio::time::interval(MAIL_INTERVAL);
    loop {
        tick.tick().await;
        match app.check_mail(&ctx, &mut attempts).await {
            Ok(()) => failures = 0,
            Err(e) => {
                warn!("checking mail failed: {e:#}");
                failures += 1;
                if failures == 5 {
                    let text = format!("I can't read your Gmail right now: {e:#}");
                    app.tell_owner(&ctx, &text).await;
                }
            }
        }
    }
}

async fn send_loop(app: Arc<App>, ctx: serenity::Context) {
    let mut tick = tokio::time::interval(SEND_INTERVAL);
    loop {
        tick.tick().await;
        let batches = app.store.take_due(now()).unwrap_or_else(|e| {
            error!("reading due claims failed: {e:#}");
            Vec::new()
        });
        for batch in batches {
            if let Err(e) = app.send_batch(&ctx, &batch).await {
                error!("finishing a request failed: {e:#}");
            }
            app.refresh(&ctx, batch.order_id).await;
        }
    }
}
