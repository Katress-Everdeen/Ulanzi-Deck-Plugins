# Discord Plugin für Ulanzi Deck Linux

Steuere Discord direkt von deinem Ulanzi-Deck: Mikrofon stumm/an, Deafen, Ein-/Ausgabegerät wechseln und Soundboard — alles mit Live-Zustandsanzeige auf den Tasten.

## Funktionen

| Aktion | Beschreibung |
|---|---|
| **Mute Toggle** | Mikrofon stumm schalten / einschalten |
| **Deafen Toggle** | Alles stumm schalten (Deafen) / aufheben |
| **Set Input Device** | Eingabegerät (Mikrofon) wechseln |
| **Set Output Device** | Ausgabegerät (Lautsprecher/Kopfhörer) wechseln |
| **Play Discord Sound** | Discord-Soundboard-Sound abspielen (Standard + Server-Sounds) |
| **Play Local Sound** | Lokale Audiodatei abspielen (absoluter Pfad) |

### Live State (auf Tasten sichtbar)

| Variable | Wert |
|---|---|
| `{discord.muted}` | `true` / `false` |
| `{discord.deafened}` | `true` / `false` |
| `{discord.input_device}` | Name des aktuellen Eingabegeräts |
| `{discord.output_device}` | Name des aktuellen Ausgabegeräts |

Mit **Show Live State** an der Taste leuchtet z.B. eine Mute-Taste rot wenn das Mikrofon stumm ist, grün wenn aktiv — genau wie beim OBS-Plugin.

---

## Setup

### Schritt 1: Discord Developer App erstellen

1. Öffne [https://discord.com/developers/applications](https://discord.com/developers/applications)
2. Klicke **New Application** → gib einen Namen ein (z.B. „Ulanzi Deck")
3. Im linken Menü: **OAuth2**
4. Notiere dir **Client ID** und **Client Secret** (unter „Client information")
5. Unter **Redirects**: füge `http://localhost` hinzu → **Save Changes**
6. Unter **RPC Origins**: füge `http://localhost` hinzu → **Save Changes**
7. Im linken Menü: **Rich Presence** → aktiviere es (falls gefragt)

> **Hinweis:** Discord erlaubt RPC-Zugriff während der Entwicklung nur für eingetragene Tester.  
> Unter **App Testers** kannst du bis zu 50 Discord-Konten hinzufügen, die das Plugin nutzen dürfen.  
> Für den eigenen Account reicht es, den eigenen Discord-Benutzernamen einzutragen.

### Schritt 2: Plugin installieren

```bash
# Plugin bauen und paketieren (Rust + WASM-Target erforderlich):
./build.sh

# Plugin installieren:
ulanzictl plugin install discord.ulanziplugin
```

Oder in der App: **Plugins → Install Plugin…** → `discord.ulanziplugin` auswählen.

### Schritt 3: Client ID und Secret eintragen

1. In Ulanzi Deck: **Plugins → Installed → Discord**
2. **Client ID** eintragen (aus Schritt 1)
3. **Client Secret** eintragen (aus Schritt 1)
4. Einstellungen speichern

### Schritt 4: Einmalige Autorisierung

Beim ersten Start öffnet Discord automatisch einen Autorisierungs-Dialog:

> „Ulanzi Deck möchte auf folgendes zugreifen: RPC, Voice Read, Voice Write"

Bestätige mit **Authorize**. Danach läuft die Verbindung automatisch im Hintergrund.

Der Token wird sicher im System-Keyring gespeichert — du musst dich nie wieder manuell anmelden.

### Schritt 5: Aktionen auf Tasten ziehen

Öffne im Ulanzi-Deck-App die Aktionsliste (rechts). Du siehst nun eine Kategorie **Discord** mit allen Aktionen.

**Empfohlenes Discord-Profil:**

| Taste | Aktion | Live State |
|---|---|---|
| Taste 1 | Mute Toggle | Rot = stumm, Grün = aktiv |
| Taste 2 | Deafen Toggle | Rot = deafen, Grün = aktiv |
| Taste 3 | Set Input Device | Picker für Eingabegeräte |
| Taste 4 | Set Output Device | Picker für Ausgabegeräte |
| Taste 5–8 | Play Discord Sound | Soundboard-Sounds |

---

## Status-Anzeige

Der Plugin-Status erscheint neben „Discord" in der Plugin-Liste:

| Status | Bedeutung |
|---|---|
| 🟢 **Verbunden** | Discord läuft und Plugin ist authentifiziert |
| 🟡 **Verbinde mit Discord…** | Handshake läuft |
| 🟡 **Authentifiziere…** | OAuth2-Flow läuft |
| 🔴 **Discord nicht erreichbar** | Discord läuft nicht – Plugin versucht alle 5s neu |
| 🔴 **Client ID fehlt** | Einstellungen unvollständig |

---

## Lokale Sounds

Für lokale Audiodateien gibt es zwei Wege:

**Option A – Plugin `play_local_sound`:**  
Trage den absoluten Pfad ein (z.B. `/home/user/sounds/beep.wav`).  
Das Plugin versucht die Datei über den Host zu laden.

**Option B (empfohlen) – eingebauter „Play Sound"-Action:**  
In Ulanzi Deck gibt es bereits eine eingebaute Aktion **Audio → Play Sound** die lokale Dateien direkt abspielen kann, ohne Plugin. Diese ist für lokale Sounds die bessere Wahl.

---

## Bauen (für Entwickler)

```bash
# Rust und WASM-Target installieren (einmalig):
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup target add wasm32-wasip2

# Tests lokal ausführen (kein WASM-Target nötig):
cargo test

# WASM bauen und paketieren:
./build.sh
```

Das Projekt nutzt `ulanzi-plugin` aus dem offiziellen [Ulanzi-Deck-Linux-Repository](https://github.com/slawomirpopowicz/Ulanzi-Deck-Linux).

---

## Fehlerbehebung

**Plugin verbindet sich nicht:**
- Ist Discord geöffnet und eingeloggt?
- Prüfe ob die Client ID korrekt eingetragen ist
- Logs: `journalctl --user -u ulanzi-deckd -f` oder `ULANZI_LOG=debug` setzen

**„Discord nicht erreichbar":**
- Discord öffnen → Plugin verbindet sich automatisch innerhalb von 5 Sekunden

**Autorisierungs-Dialog erscheint nicht:**
- Stelle sicher, dass dein Discord-Account unter **App Testers** eingetragen ist
- Oder: Gespeicherten Token löschen: `ulanzictl plugin restart discord`

**Soundboard leer:**
- Du musst in einem Voice-Channel sein, damit Discord Soundboard-Sounds zurückgibt
- Server-Sounds sind nur in Servern verfügbar, denen du angehörst
