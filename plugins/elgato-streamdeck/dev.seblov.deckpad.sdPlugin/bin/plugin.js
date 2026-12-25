#!/usr/bin/env node
"use strict";

/**
 * Zero-dependency Elgato Stream Deck SDK v2 plugin for DeckPad.
 * Connects to Elgato Stream Deck over local WebSocket and forwards button presses
 * to `deckpad-daemon` via its length-prefixed JSON IPC pipe/socket.
 */

const net = require("node:net");
const crypto = require("node:crypto");
const path = require("node:path");

function parseArgs(argv) {
  const args = {};
  for (let i = 2; i < argv.length; i += 2) {
    const key = argv[i];
    const value = argv[i + 1];
    if (key && key.startsWith("-")) {
      args[key.slice(1)] = value;
    }
  }
  return args;
}

function defaultDeckPadEndpoint() {
  if (process.platform === "win32") {
    return "\\\\.\\pipe\\deckpad_ipc";
  }
  const runtimeDir = process.env.XDG_RUNTIME_DIR || "/tmp";
  return path.join(runtimeDir, "deckpad.sock");
}

function sendDeckPadCommand(command) {
  return new Promise((resolve, reject) => {
    const endpoint = defaultDeckPadEndpoint();
    const payload = Buffer.from(JSON.stringify(command), "utf8");
    const header = Buffer.alloc(4);
    header.writeUInt32LE(payload.length, 0);

    const sock = net.createConnection(endpoint, () => {
      sock.write(Buffer.concat([header, payload]));
    });

    const chunks = [];
    let expectedLen = null;

    sock.setTimeout(1500, () => {
      sock.destroy();
      reject(new Error("DeckPad IPC timed out"));
    });

    sock.on("data", (chunk) => {
      chunks.push(chunk);
      const buf = Buffer.concat(chunks);
      if (expectedLen === null && buf.length >= 4) {
        expectedLen = buf.readUInt32LE(0);
      }
      if (expectedLen !== null && buf.length >= 4 + expectedLen) {
        sock.end();
        try {
          const json = buf.subarray(4, 4 + expectedLen).toString("utf8");
          resolve(JSON.parse(json));
        } catch (err) {
          reject(err);
        }
      }
    });

    sock.on("error", (err) => reject(err));
  });
}

// Minimal RFC6455 client WebSocket over Node's built-in `net` module.
function connectStreamDeckWs(port, onOpen, onMessage) {
  const key = crypto.randomBytes(16).toString("base64");
  const sock = net.createConnection({ host: "127.0.0.1", port: Number(port) }, () => {
    sock.write(
      [
        `GET / HTTP/1.1`,
        `Host: 127.0.0.1:${port}`,
        `Upgrade: websocket`,
        `Connection: Upgrade`,
        `Sec-WebSocket-Key: ${key}`,
        `Sec-WebSocket-Version: 13`,
        "",
        "",
      ].join("\r\n")
    );
  });

  let upgraded = false;
  let buffer = Buffer.alloc(0);

  function sendJson(obj) {
    const data = Buffer.from(JSON.stringify(obj), "utf8");
    const mask = crypto.randomBytes(4);
    let header;
    if (data.length < 126) {
      header = Buffer.alloc(2);
      header[0] = 0x81;
      header[1] = 0x80 | data.length;
    } else if (data.length < 65536) {
      header = Buffer.alloc(4);
      header[0] = 0x81;
      header[1] = 0x80 | 126;
      header.writeUInt16BE(data.length, 2);
    } else {
      header = Buffer.alloc(10);
      header[0] = 0x81;
      header[1] = 0x80 | 127;
      header.writeBigUInt64BE(BigInt(data.length), 2);
    }
    const masked = Buffer.alloc(data.length);
    for (let i = 0; i < data.length; i++) {
      masked[i] = data[i] ^ mask[i % 4];
    }
    sock.write(Buffer.concat([header, mask, masked]));
  }

  function drainFrames() {
    while (buffer.length >= 2) {
      const opcode = buffer[0] & 0x0f;
      const isMasked = (buffer[1] & 0x80) !== 0;
      let payloadLen = buffer[1] & 0x7f;
      let offset = 2;
      if (payloadLen === 126) {
        if (buffer.length < 4) return;
        payloadLen = buffer.readUInt16BE(2);
        offset = 4;
      } else if (payloadLen === 127) {
        if (buffer.length < 10) return;
        payloadLen = Number(buffer.readBigUInt64BE(2));
        offset = 10;
      }
      const maskOffset = isMasked ? 4 : 0;
      if (buffer.length < offset + maskOffset + payloadLen) return;
      let payload = buffer.subarray(offset + maskOffset, offset + maskOffset + payloadLen);
      if (isMasked) {
        const maskKey = buffer.subarray(offset, offset + 4);
        payload = Buffer.from(payload);
        for (let i = 0; i < payload.length; i++) {
          payload[i] ^= maskKey[i % 4];
        }
      }
      buffer = buffer.subarray(offset + maskOffset + payloadLen);

      if (opcode === 0x08) {
        sock.end();
        return;
      }
      if (opcode === 0x01) {
        try {
          onMessage(JSON.parse(payload.toString("utf8")), sendJson);
        } catch {
          // ignore malformed frames
        }
      }
    }
  }

  sock.on("data", (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    if (!upgraded) {
      const idx = buffer.indexOf("\r\n\r\n");
      if (idx === -1) return;
      upgraded = true;
      buffer = buffer.subarray(idx + 4);
      onOpen(sendJson);
    }
    drainFrames();
  });

  sock.on("close", () => process.exit(0));
  sock.on("error", () => process.exit(1));
}

async function handleKeyDown(msg, sendJson) {
  const action = msg.action;
  const context = msg.context;
  const settings = (msg.payload && msg.payload.settings) || {};

  try {
    if (action === "dev.seblov.deckpad.play-sound") {
      const index = Math.max(1, Number.parseInt(settings.soundIndex || "1", 10) || 1);
      const routing = settings.routing && settings.routing !== "default" ? settings.routing : null;
      await sendDeckPadCommand({ PlayIndex: { index, routing } });
    } else if (action === "dev.seblov.deckpad.stop-all") {
      await sendDeckPadCommand("StopAll");
    } else if (action === "dev.seblov.deckpad.toggle-pause") {
      await sendDeckPadCommand("TogglePause");
    } else if (action === "dev.seblov.deckpad.toggle-mic-mute") {
      const statusResp = await sendDeckPadCommand("GetStatus");
      const currentlyMuted = Boolean(statusResp && statusResp.Status && statusResp.Status.mic_muted);
      await sendDeckPadCommand({ SetMicMuted: !currentlyMuted });
    } else if (action === "dev.seblov.deckpad.adjust-volume") {
      const delta = Number.parseFloat(settings.deltaDb ?? "-3");
      const statusResp = await sendDeckPadCommand("GetStatus");
      const currentDb = Number(
        (statusResp && statusResp.Status && statusResp.Status.master_volume_db) || 0
      );
      const nextDb = Math.max(-30, Math.min(6, currentDb + (Number.isFinite(delta) ? delta : -3)));
      await sendDeckPadCommand({ SetMasterVolumeDb: nextDb });
    }
    sendJson({ event: "showOk", context });
  } catch {
    sendJson({ event: "showAlert", context });
  }
}

const args = parseArgs(process.argv);
if (!args.port || !args.pluginUUID || !args.registerEvent) {
  console.error("DeckPad Stream Deck plugin must be launched by Elgato Stream Deck.");
  process.exit(1);
}

connectStreamDeckWs(
  args.port,
  (sendJson) => {
    sendJson({ event: args.registerEvent, uuid: args.pluginUUID });
  },
  (msg, sendJson) => {
    if (msg.event === "keyDown") {
      handleKeyDown(msg, sendJson);
    }
  }
);
