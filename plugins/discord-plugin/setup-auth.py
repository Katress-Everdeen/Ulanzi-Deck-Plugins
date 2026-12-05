#!/usr/bin/env python3
"""
Discord Token-Setup für das Ulanzi Deck Plugin.

Liest Client-ID und Secret aus den Plugin-Configs, erneuert den Token
still per Refresh — und nur wenn das fehlschlägt, erscheint einmalig
der Bestätigungs-Dialog in Discord (ein Klick).

Einfach ausführen:
    python3 setup-auth.py
"""

import socket
import json
import struct
import os
import sys
import urllib.request
import urllib.parse
import urllib.error

SETTINGS = os.path.expanduser("~/.config/ulanzi-deck/settings.toml")
SECRETS  = os.path.expanduser("~/.config/ulanzi-deck/plugin-secrets.toml")


def read_toml(path):
    """Minimaler TOML-Reader für flache [section] key = "value" Dateien."""
    result = {}
    section = None
    if not os.path.exists(path):
        return result
    with open(path) as f:
        for line in f:
            line = line.strip()
            if line.startswith("[") and line.endswith("]"):
                section = line[1:-1]
                result[section] = {}
            elif "=" in line and section is not None:
                key, _, val = line.partition("=")
                key = key.strip()
                val = val.strip()
                if val.startswith('"') and val.endswith('"'):
                    val = val[1:-1]
                result[section][key] = val
    return result


def write_secrets(discord_secrets):
    """Schreibt die [discord]-Sektion in plugin-secrets.toml, andere bleiben."""
    lines = []
    if os.path.exists(SECRETS):
        with open(SECRETS) as f:
            content = f.read()
        # Entferne die alte [discord]-Sektion, behalte den Rest.
        keep = True
        for line in content.splitlines(keepends=True):
            if line.strip() == "[discord]":
                keep = False
                continue
            if line.startswith("[") and line.endswith("]\n"):
                keep = True
            if keep:
                lines.append(line)
        if lines and not lines[0].startswith("\n"):
            pass
    section = "[discord]\n" + "".join(
        f'{k} = {json.dumps(v)}\n' for k, v in discord_secrets.items()
    )
    text = "".join(lines)
    if text and not text.endswith("\n\n"):
        text = text.rstrip("\n") + "\n\n"
    with open(SECRETS, "w") as f:
        f.write(text + section)
    os.chmod(SECRETS, 0o600)


def encode(opcode, data):
    body = json.dumps(data).encode()
    return struct.pack("<II", opcode, len(body)) + body


def decode(sock):
    header = b""
    while len(header) < 8:
        chunk = sock.recv(8 - len(header))
        if not chunk:
            raise ConnectionError("Socket geschlossen")
        header += chunk
    opcode, length = struct.unpack("<II", header)
    body = b""
    while len(body) < length:
        chunk = sock.recv(length - len(body))
        if not chunk:
            raise ConnectionError("Socket geschlossen")
        body += chunk
    return opcode, json.loads(body)


def http_post_form(url, data):
    req = urllib.request.Request(
        url,
        data=urllib.parse.urlencode(data).encode(),
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "User-Agent": "DiscordBot (https://github.com, 1.0)",
        },
        method="POST",
    )
    with urllib.request.urlopen(req) as resp:
        return json.loads(resp.read())


def main():
    print("Discord Token-Setup — Ulanzi Deck")
    print("=" * 36)

    # Client-ID und Secret aus den Plugin-Configs lesen.
    settings = read_toml(SETTINGS)
    secrets = read_toml(SECRETS)
    client_id = settings.get("plugins.discord.settings", {}).get("client_id", "")
    client_secret = secrets.get("discord", {}).get("client_secret", "")

    if not client_id:
        print("Fehler: Client ID fehlt in den Plugin-Einstellungen.")
        sys.exit(1)

    if not client_secret:
        print("Client Secret ist noch nicht gespeichert — einmalig abfragen:")
        client_secret = input("Client Secret: ").strip()
        if not client_secret:
            print("Abgebrochen.")
            sys.exit(1)
        # Für spätere Läufe merken (Refresh braucht es jedes Mal).
        discord_secrets = secrets.get("discord", {})
        discord_secrets["client_secret"] = client_secret
        write_secrets(discord_secrets)
        print("  → Gespeichert.")
    else:
        discord_secrets = secrets.get("discord", {})
    refresh_token = discord_secrets.get("refresh_token", "")

    print(f"  → Client ID: {client_id[:8]}… gefunden")
    if refresh_token:
        print("▸ Erneuere Token per Refresh…")
        try:
            tokens = http_post_form("https://discord.com/api/oauth2/token", {
                "client_id": client_id,
                "client_secret": client_secret,
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
            })
            discord_secrets["access_token"] = tokens["access_token"]
            discord_secrets["refresh_token"] = tokens["refresh_token"]
            write_secrets(discord_secrets)
            print("  → Token erneuert, kein Klick nötig. ✓")
            print("  Neustart: ulanzictl plugin restart discord")
            return
        except Exception as e:
            print(f"  → Refresh fehlgeschlagen ({e}), Dialog nötig.")

    # 2) IPC-Flow: einmal in Discord bestätigen.
    path = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "discord-ipc-0")
    print(f"▸ Verbinde mit Discord ({path})…")
    try:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(90)
        sock.connect(path)
    except Exception as e:
        print(f"Fehler: {e} — läuft Discord?")
        sys.exit(1)

    sock.sendall(encode(0, {"v": 1, "client_id": client_id}))
    op, resp = decode(sock)
    if resp.get("evt") != "READY":
        print(f"Handshake-Fehler: {resp}")
        sys.exit(1)
    print("  → Handshake OK")

    print("▸ Bitte in Discord auf 'Autorisieren' klicken…")
    sock.sendall(encode(1, {
        "cmd": "AUTHORIZE",
        "args": {"client_id": client_id, "scopes": ["rpc", "rpc.voice.read", "rpc.voice.write"]},
        "nonce": "1",
    }))
    op, resp = decode(sock)
    sock.close()

    if resp.get("evt") == "ERROR":
        # Manche Discord-Versionen nehmen die Voice-Scopes nicht.
        print("  → Voice-Scopes abgelehnt, versuche nur 'rpc'…")
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(90)
        sock.connect(path)
        sock.sendall(encode(0, {"v": 1, "client_id": client_id}))
        decode(sock)
        sock.sendall(encode(1, {
            "cmd": "AUTHORIZE",
            "args": {"client_id": client_id, "scopes": ["rpc"]},
            "nonce": "1",
        }))
        op, resp = decode(sock)
        sock.close()
        if resp.get("evt") == "ERROR":
            print(f"Fehler: {resp['data']}")
            sys.exit(1)

    code = resp.get("data", {}).get("code")
    if not code:
        print(f"Kein Code erhalten: {resp}")
        sys.exit(1)
    print("  → Code erhalten")

    print("▸ Tausche Code gegen Token…")
    try:
        tokens = http_post_form("https://discord.com/api/oauth2/token", {
            "client_id": client_id,
            "client_secret": client_secret,
            "code": code,
            "grant_type": "authorization_code",
        })
    except urllib.error.HTTPError as e:
        print(f"Fehler beim Token-Exchange: HTTP {e.code}: {e.read().decode()}")
        sys.exit(1)

    discord_secrets["access_token"] = tokens["access_token"]
    discord_secrets["refresh_token"] = tokens["refresh_token"]
    write_secrets(discord_secrets)
    print("  → Token gespeichert. ✓")
    print("Neustart: ulanzictl plugin restart discord")


if __name__ == "__main__":
    main()
