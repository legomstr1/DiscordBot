// Receives forwarded receipts and holds them until the bot collects and deletes them.

import { DurableObject } from "cloudflare:workers";
import { address } from "./address";

interface Bindings extends Env {
  /** Optional secret: lets the owner forward receipts by hand. */
  OWNER_EMAIL?: string;
}

// Durable Objects store at most 2 MB per row.
const MAX_BYTES = 1_900_000;
const KEEP_MS = 7 * 24 * 60 * 60 * 1000;

export class Inbox extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS emails (id TEXT PRIMARY KEY, received INTEGER NOT NULL, raw BLOB NOT NULL)",
    );
  }

  add(id: string, raw: ArrayBuffer): void {
    const now = Date.now();
    this.ctx.storage.sql.exec("DELETE FROM emails WHERE received < ?", now - KEEP_MS);
    this.ctx.storage.sql.exec("INSERT OR IGNORE INTO emails VALUES (?, ?, ?)", id, now, raw);
  }

  list(): string[] {
    const rows = this.ctx.storage.sql.exec<{ id: string }>(
      "SELECT id FROM emails ORDER BY received, rowid",
    );
    return rows.toArray().map((row) => row.id);
  }

  read(id: string): ArrayBuffer | null {
    const rows = this.ctx.storage.sql.exec<{ raw: ArrayBuffer }>(
      "SELECT raw FROM emails WHERE id = ?",
      id,
    );
    return rows.toArray()[0]?.raw ?? null;
  }

  remove(id: string): void {
    this.ctx.storage.sql.exec("DELETE FROM emails WHERE id = ?", id);
  }
}

const sha256 = (text: string) => crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));

async function authorized(request: Request, env: Env): Promise<boolean> {
  if (!env.INBOX_TOKEN) return false;
  const given = request.headers.get("Authorization") ?? "";
  // Hashing first gives both sides the same length, which the comparison needs.
  const [a, b] = await Promise.all([sha256(given), sha256(`Bearer ${env.INBOX_TOKEN}`)]);
  return crypto.subtle.timingSafeEqual(a, b);
}

export default {
  async email(message, env) {
    // Forwarding rewrites the envelope sender (message.from), so check the From header. It can be
    // forged; the bot checks Cloudflare's verdict on that and warns the owner.
    const from = address(message.headers.get("From") ?? "");
    const allowed = `${env.SENDERS},${env.OWNER_EMAIL ?? ""}`.toLowerCase().split(",");
    if (!from || !allowed.map((a) => a.trim()).includes(from)) {
      message.setReject("This address only accepts delivery receipts");
      return;
    }
    if (message.rawSize > MAX_BYTES) {
      message.setReject("Message too large");
      return;
    }
    // Redelivered mail keeps its Message-ID, so it gets the same ID here and isn't handled twice.
    const messageId = message.headers.get("Message-ID");
    const id = messageId
      ? new Uint8Array(await sha256(messageId)).toHex()
      : crypto.randomUUID();
    const raw = await new Response(message.raw).arrayBuffer();
    await env.INBOX.getByName("inbox").add(id, raw);
  },

  async fetch(request, env) {
    if (!(await authorized(request, env))) return new Response("Unauthorized", { status: 401 });
    const inbox = env.INBOX.getByName("inbox");
    const { pathname } = new URL(request.url);
    if (pathname === "/emails" && request.method === "GET") {
      return Response.json(await inbox.list());
    }
    const id = /^\/emails\/([\w-]+)$/.exec(pathname)?.[1];
    if (id && request.method === "GET") {
      const raw = await inbox.read(id);
      if (raw) return new Response(raw, { headers: { "Content-Type": "message/rfc822" } });
    }
    if (id && request.method === "DELETE") {
      await inbox.remove(id);
      return new Response(null, { status: 204 });
    }
    return new Response("Not found", { status: 404 });
  },
} satisfies ExportedHandler<Bindings>;
