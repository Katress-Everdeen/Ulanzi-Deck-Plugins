#!/usr/bin/env python3
"""Probt undokumentierte RPC-Command-Namen für Soundboard über IPC."""

import socket
import json
import struct
import os
import sys

CLIENT_ID = "1578789883152040117"

def encode(opcode, data):
    body = json.dumps(data).encode()
    return struct.pack("<II", opcode, len(body)) + body

def decode(sock):
    header = b""
    while len(header) < 8:
        chunk = sock.recv(8 - len(header))
        if not chunk:
            raise ConnectionError("closed")
        header += chunk
    op, length = struct.unpack("<II", header)
    body = b""
    while len(body) < length:
        chunk = sock.recv(length - len(body))
        if not chunk:
            raise ConnectionError("closed")
        body += chunk
    return op, json.loads(body)

def main():
    token_file = os.path.expanduser("~/.config/ulanzi-deck/plugin-secrets.toml")
    access_token = None
    with open(token_file) as f:
        for line in f:
            if line.strip().startswith("access_token"):
                access_token = line.split('"')[1]
    if not access_token:
        print("kein access_token gefunden")
        sys.exit(1)

    path = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "discord-ipc-0")
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(path)

    sock.sendall(encode(0, {"v": 1, "client_id": CLIENT_ID}))
    op, resp = decode(sock)
    print("READY ok" if resp.get("evt") == "READY" else f"handshake: {resp}")

    sock.sendall(encode(1, {
        "cmd": "AUTHENTICATE",
        "args": {"access_token": access_token},
        "nonce": "a1",
    }))
    op, resp = decode(sock)
    print("AUTHENTICATE:", resp.get("evt") or resp.get("data", {}).get("user", {}).get("username", "?"))

    candidates = [
        "SEND_SOUNDBOARD_SOUND",
        "PLAY_SOUNDBOARD_SOUND",
        "SOUNDBOARD_SEND",
        "SEND_SOUNDBOARD",
        "PLAY_SOUND",
        "SOUNDBOARD_PLAY",
        "SEND_VOICE_CHANNEL_EFFECT",
        "VOICE_CHANNEL_EFFECT_SEND",
        "SEND_CHANNEL_EFFECT",
        "SET_SOUNDBOARD_SOUND",
        "SOUNDBOARD",
        "GET_SOUNDBOARD_SOUNDS",   # bekannt: funktioniert — als Kontrolle
    ]

    # Erst: in welchem Voice-Channel ist der User?
    sock.sendall(encode(1, {"cmd": "GET_SELECTED_VOICE_CHANNEL", "args": {}, "nonce": "vc"}))
    op, resp = decode(sock)
    print("Voice-Channel:", json.dumps(resp.get("data"))[:150])
    channel_guild = None
    if resp.get("data"):
        channel_guild = resp["data"].get("guild_id")
    print("Channel-Guild:", channel_guild)

    # Sounds der aktuellen Guild holen
    chosen = None
    sock.sendall(encode(1, {"cmd": "GET_SOUNDBOARD_SOUNDS", "args": {}, "nonce": "sb"}))
    op, resp = decode(sock)
    for s in resp.get("data", []):
        if channel_guild and s.get("guild_id") == channel_guild:
            chosen = s
            break
    if not chosen and resp.get("data"):
        chosen = resp["data"][0]
    print("Gewählter Sound:", chosen["name"], chosen["sound_id"], "guild", chosen.get("guild_id"))

    for args in [
        {"sound_id": chosen["sound_id"], "source_guild_id": chosen.get("guild_id")},
        {"sound_id": chosen["sound_id"], "guild_id": chosen.get("guild_id")},
        {"sound_id": chosen["sound_id"]},
    ]:
        sock.sendall(encode(1, {"cmd": "PLAY_SOUNDBOARD_SOUND", "args": args, "nonce": "p"}))
        op, resp = decode(sock)
        print(f"PLAY {list(args.keys())}: {json.dumps(resp)[:200]}")

    sock.close()

if __name__ == "__main__":
    main()
