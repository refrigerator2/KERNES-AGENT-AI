# Offline Hazard Propagation & Sync Architecture (Zero-Internet)

> **Purpose:** Reference document for the team (`Misha`, `Tsimur`, `Andrii`) comparing and combining offline hazard-sharing mechanisms during blackouts / telecom outages — both for the **live B#L hackathon demo** and for the **city-wide production pitch**.

---

## 1. Core Principle: Transport-Agnostic Delta Protocol

Instead of coupling hazard propagation to a single radio technology, **Nawigator Kryzysowy** uses one ultra-compact, tamper-evident delta format (`< 200 bytes` per blockade):

```json
{
  "id": 12,
  "street": "Świętokrzyska / Nowy Świat",
  "lat": 52.2356,
  "lon": 21.0169,
  "type": "fire",
  "radius_m": 100,
  "blocks_foot": true,
  "blocks_vehicle": true,
  "status": "confirmed",
  "confirmed_count": 3,
  "ts": 1796517120,
  "hash": "9f4a...c81e"
}
```

### Built-in Anti-Fake / Anti-Panic Protection (Already in Repo)
Decentralized crisis networks are vulnerable to false rumors and panic. Our existing engine solves this natively:
- **Verification States:** `unverified` (yellow) vs `confirmed` (red) + `confirmed_count` deduplication.
- **Human-in-the-Loop Gate:** Closing major arterial roads or resolving conflicts requires operator approval via **ACP `session/request_permission`**.
- **Tamper-Evident Integrity:** Every state mutation is chained in the **SHA-256 Black Box (`audit_log`)**.

---

## 2. Layer 1 — Live Hackathon Demo: Local Wi-Fi Hotspot (LAN Sync)

Wi-Fi is a **local radio network** — it requires **zero internet and zero cell towers**.

### How It Works
1. One laptop (or powerbank-backed mini-PC in a shelter / metro station) runs the Go dashboard bound to **`0.0.0.0:8080`** (not just `127.0.0.1`).
2. Nearby phones join the local Wi-Fi network (e.g., `Nawigator-Kryzysowy-Offline`) with no internet access.
3. Users open `http://<LAPTOP_LAN_IP>:8080` in any standard mobile browser — **no app install needed**.
4. All assets (`warsaw_roads.geojson`, `tokens.css`, JS, SQLite WAL) are served locally from disk (**0 external CDNs**).
5. When any user submits a hazard report or photo from their phone, it writes to `data/crisis.db` (WAL mode) and updates every connected device live via SSE/polling.

### Reliable Demo Setup on Stage (No Internet Required)
- **Recommended:** Enable **Mobile Hotspot** on an **Android phone (e.g., Pixel)** and **turn OFF Mobile Data** (so there is genuinely zero internet). Connect the Mac + iPhone/other phones to that hotspot.
- Find the Mac's LAN IP via:
  ```bash
  ipconfig getifaddr en0
  ```
- Open `http://<MAC_IP>:8080` on the phones and show Wi-Fi/internet disabled while routes, blockades, and Black Box hashes sync live.
- *(Note: Android hotspots stay active without mobile data; iOS hotspots sometimes auto-disable when cellular data is turned off.)*

---

## 3. Layer 2 — City-Wide Production Scale: BLE Mesh + Emergency Hubs

For city-wide propagation during a full blackout **without requiring citizens to buy any extra hardware**:

### A. 99% Citizens — BLE / Wi-Fi Direct Mesh (Store-and-Forward / Epidemic Gossip)
- Native mobile clients use **BLE advertising / GATT**, **iOS MultipeerConnectivity**, and **Android Nearby Connections**.
- When User A reports a fire, their phone stores the signed `< 200 byte` delta packet.
- Whenever User A walks past User B (within `30–100 m`), both phones silently exchange missing deltas in their pockets.
- User B carries those deltas to the next neighborhood and syncs with User C — hazard data spreads across Warsaw organically ("by foot") with zero servers.
- *(Technical note: Background BLE Mesh requires a native iOS/Android client because web browsers restrict background BLE broadcasting for security.)*

### B. 1% Key Nodes — Emergency Accelerator Hubs (Wi-Fi + LoRa / Meshtastic)
- Regular citizens **do not** buy LoRa hardware.
- Cheap LoRa / Meshtastic relays (~$25) are placed **only** on ~10–20 strategic nodes: metro shelters, hospitals, ambulances, fire trucks, and volunteer stations.
- A citizen's phone automatically drops its collected BLE deltas when passing a metro station or ambulance → the hub broadcasts the `< 200 byte` packet **5–15 km across Warsaw over LoRa in ~2 seconds** → other hubs rebroadcast it locally to citizens via BLE/Wi-Fi.

### C. Opportunistic Uplink (AirTag-Style Fallback)
- If any single node briefly regains LTE, Starlink, or satellite connectivity, it automatically syncs deltas with neighboring hubs.

### D. Optional Browser-Only Fallback: Offline QR-Code Sync
- Because 3–5 active blockades fit in `~250 bytes`, a web user can tap **"Udostępnij offline (QR)"** to show a single QR code that another passerby scans with their camera to import active blockades with zero radio setup.

---

## 4. Recommended 20-Second Pitch Framing for B#L Judges

> *"In our live demo, we run 100% offline over a local Wi-Fi hotspot with zero internet and zero external CDNs. Because every blockade delta is under 200 bytes and signed by our SHA-256 Black Box, the engine is completely transport-agnostic: in production, regular smartphones carry these deltas automatically in the background via BLE/Wi-Fi Direct Mesh, while emergency hubs in metro shelters and ambulances bridge them across Warsaw over LoRa — and our ACP permission gate prevents fake rumors from poisoning the network."*
