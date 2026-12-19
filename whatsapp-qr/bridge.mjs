import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import makeWASocket, {
  DisconnectReason,
  downloadMediaMessage,
  useMultiFileAuthState,
} from '@whiskeysockets/baileys';
import qrcode from 'qrcode-terminal';

const PD_FX_URL = (process.env.PD_FX_SERVER_URL || 'http://127.0.0.1:3080').replace(/\/+$/, '');
const BRIDGE_PORT = Number(process.env.PD_FX_WA_QR_PORT || 3081);
const INTERNAL_SECRET = process.env.PD_FX_INTERNAL_SECRET || 'change-me-local-bridge-secret';
const ALLOWED_NUMBERS = (process.env.PD_FX_WA_ALLOWED_NUMBERS || '')
  .split(',')
  .map((s) => s.replace(/[^0-9]/g, ''))
  .filter(Boolean);

function signBody(raw) {
  return crypto.createHmac('sha256', INTERNAL_SECRET).update(raw).digest('hex');
}

function verifySignature(req, raw) {
  const provided = String(req.headers['x-pd-fx-signature'] || '');
  const expected = signBody(raw);
  const a = Buffer.from(provided, 'utf8');
  const b = Buffer.from(expected, 'utf8');
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}

async function postToRust(payload) {
  const raw = Buffer.from(JSON.stringify(payload), 'utf8');
  const res = await fetch(`${PD_FX_URL}/api/internal/whatsapp-qr/ingest`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      'x-pd-fx-signature': signBody(raw),
    },
    body: raw,
  });
  return res.json();
}

function inferSlot(caption = '', kind = 'video') {
  const l = caption.toLowerCase();
  if (l.includes('#meme')) return 'meme';
  if (l.includes('#logo')) return 'logo';
  if (l.includes('#ref')) return 'references';
  if (l.includes('#shop') || l.includes('#product')) return 'shop_images';
  if (l.includes('#main')) return 'main';
  if (kind === 'video') return 'main';
  if (kind === 'image') return 'shop_images';
  if (kind === 'audio') return 'audio';
  return 'references';
}

const authDir = path.resolve('auth_info_baileys');
fs.mkdirSync(authDir, { recursive: true });
const { state, saveCreds } = await useMultiFileAuthState(authDir);
const tempUploadDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pd-fx-qr-'));

let sock = null;
async function startSocket() {
  sock = makeWASocket({ auth: state, printQRInTerminal: false });
  sock.ev.on('creds.update', saveCreds);

  sock.ev.on('connection.update', ({ connection, lastDisconnect, qr }) => {
    if (qr) {
      console.log('\n[pd-fx whatsapp-qr] Scan in WhatsApp -> Linked Devices:');
      qrcode.generate(qr, { small: true });
    }
    if (connection === 'close') {
      const code = lastDisconnect?.error?.output?.statusCode;
      if (code !== DisconnectReason.loggedOut) setTimeout(startSocket, 3000);
    } else if (connection === 'open') {
      console.log('[pd-fx whatsapp-qr] Shop WhatsApp QR Bridge connected!');
    }
  });

  sock.ev.on('messages.upsert', async ({ messages, type }) => {
    if (type !== 'notify') return;
    for (const msg of messages) {
      if (!msg.message || msg.key.fromMe) continue;
      const jid = msg.key.remoteJid;
      if (!jid || jid === 'status@broadcast') continue;

      const phone = String(msg.key.participant || jid).split('@')[0].replace(/[^0-9]/g, '');
      if (ALLOWED_NUMBERS.length > 0 && !ALLOWED_NUMBERS.includes(phone)) continue;

      const userId = `wa_${phone}`;
      const text =
        msg.message.conversation ||
        msg.message.extendedTextMessage?.text ||
        msg.message.imageMessage?.caption ||
        msg.message.videoMessage?.caption ||
        msg.message.documentMessage?.caption ||
        '';
      const trimmed = text.trim();

      if (trimmed.toLowerCase().startsWith('/brand ')) {
        const res = await postToRust({
          user_id: userId,
          reply_to: jid,
          action: 'brand',
          text: trimmed.slice(7).trim(),
        });
        await sock.sendMessage(jid, { text: `Saved shop brand kit! Job draft: *${res.job_id}*` });
        continue;
      }

      let mediaKind = null;
      let ext = '.bin';
      if (msg.message.videoMessage) { mediaKind = 'video'; ext = '.mp4'; }
      else if (msg.message.imageMessage) { mediaKind = 'image'; ext = '.jpg'; }
      else if (msg.message.audioMessage) { mediaKind = 'audio'; ext = '.ogg'; }
      else if (msg.message.documentMessage) {
        const m = msg.message.documentMessage.mimetype || '';
        const fn = msg.message.documentMessage.fileName || 'file.bin';
        mediaKind = m.startsWith('video/') ? 'video' : m.startsWith('image/') ? 'image' : 'document';
        ext = path.extname(fn) || '.bin';
      }

      if (mediaKind) {
        const buf = await downloadMediaMessage(msg, 'buffer', {});
        const origName = msg.message.documentMessage?.fileName || `wa_${Date.now()}${ext}`;
        const tmpFile = path.join(tempUploadDir, `${Date.now()}_${path.basename(origName)}`);
        fs.writeFileSync(tmpFile, buf);
        const slot = inferSlot(trimmed, mediaKind);
        const res = await postToRust({
          user_id: userId,
          reply_to: jid,
          action: 'asset',
          slot,
          file_path: tmpFile,
          original_name: origName,
        });
        if (fs.existsSync(tmpFile)) fs.unlinkSync(tmpFile);
        await sock.sendMessage(jid, {
          text: res.ok
            ? `Saved *${origName}* into \`${slot}\` (job *${res.job_id}*). Send more or reply \`go <prompt>\`!`
            : `Upload rejected: ${res.error || 'invalid file'}`,
        });
        continue;
      }

      if (/^(go|edit|render|start)\b/i.test(trimmed)) {
        const prompt = trimmed.replace(/^(go|edit|render|start)\b[:\s-]*/i, '').trim();
        const res = await postToRust({ user_id: userId, reply_to: jid, action: 'go', text: prompt });
        await sock.sendMessage(jid, {
          text: `Normalizing media & queuing *${res.job_id}* in Rust PD-FX! I'll send the finished 9:16 reel back here.`,
        });
      } else if (trimmed) {
        const res = await postToRust({ user_id: userId, reply_to: jid, action: 'prompt', text: trimmed });
        await sock.sendMessage(jid, { text: `Prompt saved on *${res.job_id}*. Send media or type \`go\`.` });
      }
    }
  });
}

await startSocket();

// Authenticated local HTTP listener so Rust `pd-fx` can push finished MP4 back to WhatsApp QR chat
http
  .createServer(async (req, res) => {
    if (req.method !== 'POST' || req.url !== '/internal/deliver') {
      res.writeHead(404).end();
      return;
    }
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const raw = Buffer.concat(chunks);
    if (!verifySignature(req, raw)) {
      res.writeHead(401).end();
      return;
    }
    const data = JSON.parse(raw.toString('utf8'));
    if (sock && data.to && data.video_path && fs.existsSync(data.video_path)) {
      await sock.sendMessage(data.to, {
        video: fs.readFileSync(data.video_path),
        caption: data.caption || `Your reel (${data.job_id}) is ready!`,
      });
    }
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ ok: true }));
  })
  .listen(BRIDGE_PORT, '127.0.0.1', () => {
    console.log(`[pd-fx whatsapp-qr] Delivery listener on http://127.0.0.1:${BRIDGE_PORT}`);
  });
