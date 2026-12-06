(() => {
  "use strict";

  const WARSAW_CENTER = { lat: 52.2319, lon: 21.0067 };
  const METERS_PER_DEG_LAT = 111320;
  const METERS_PER_DEG_LON = 111320 * Math.cos((WARSAW_CENTER.lat * Math.PI) / 180);

  const state = {
    roads: [],
    roadsByEdgeId: new Map(),
    pois: [],
    dashboard: null,
    activeMode: "foot",
    selectedHazard: "fire",
    activeRoutePayload: null,
    ocrHighlight: null,
    layers: {
      blockades: true,
      buffer: true,
      planb: true,
      unverified: true,
      pois: true,
    },
    camera: {
      centerLat: WARSAW_CENTER.lat,
      centerLon: WARSAW_CENTER.lon,
      pixelsPerMeter: 0.42,
    },
    dragging: false,
    dragStart: { x: 0, y: 0, lat: 0, lon: 0 },
  };

  const canvas = document.getElementById("map-canvas");
  const ctx = canvas.getContext("2d");

  function cssVar(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }

  function resizeCanvas() {
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.floor(window.innerWidth * dpr);
    canvas.height = Math.floor(window.innerHeight * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    renderMap();
  }

  function project(lat, lon) {
    const dxMeters = (lon - state.camera.centerLon) * METERS_PER_DEG_LON;
    const dyMeters = (state.camera.centerLat - lat) * METERS_PER_DEG_LAT;
    return {
      x: window.innerWidth * 0.56 + dxMeters * state.camera.pixelsPerMeter,
      y: window.innerHeight * 0.5 + dyMeters * state.camera.pixelsPerMeter,
    };
  }

  function fitCoords(coords) {
    if (!coords || coords.length === 0) return;
    let minLat = Infinity, maxLat = -Infinity, minLon = Infinity, maxLon = -Infinity;
    for (const pair of coords) {
      const lat = pair[0], lon = pair[1];
      if (lat < minLat) minLat = lat;
      if (lat > maxLat) maxLat = lat;
      if (lon < minLon) minLon = lon;
      if (lon > maxLon) maxLon = lon;
    }
    state.camera.centerLat = (minLat + maxLat) / 2;
    state.camera.centerLon = (minLon + maxLon) / 2;
    const spanY = Math.max((maxLat - minLat) * METERS_PER_DEG_LAT, 300);
    const spanX = Math.max((maxLon - minLon) * METERS_PER_DEG_LON, 300);
    const availW = Math.max(window.innerWidth - 460, 260);
    const availH = Math.max(window.innerHeight - 160, 260);
    state.camera.pixelsPerMeter = Math.min(Math.max(Math.min(availW / spanX, availH / spanY) * 0.72, 0.14), 1.8);
    renderMap();
  }

  function drawDottedPedestrianRoute(points, color, casing) {
    if (points.length < 2) return;
    // Soft ambient glow underneath
    ctx.save();
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.22;
    ctx.lineWidth = 14;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    points.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p.x, p.y) : ctx.lineTo(p.x, p.y)));
    ctx.stroke();
    ctx.restore();

    // Apple Maps evenly spaced dotted circles (9px diameter, 14px spacing)
    const spacing = 14;
    let carry = 0;
    for (let i = 1; i < points.length; i++) {
      const a = points[i - 1];
      const b = points[i];
      const segLen = Math.hypot(b.x - a.x, b.y - a.y);
      if (segLen < 0.5) continue;
      let dist = carry;
      while (dist <= segLen) {
        const t = dist / segLen;
        const x = a.x + (b.x - a.x) * t;
        const y = a.y + (b.y - a.y) * t;
        ctx.beginPath();
        ctx.arc(x, y, 4.5, 0, Math.PI * 2);
        ctx.fillStyle = color;
        ctx.fill();
        ctx.lineWidth = 2;
        ctx.strokeStyle = casing;
        ctx.stroke();
        dist += spacing;
      }
      carry = dist - segLen;
    }
  }

  function drawSolidVehicleRoute(points, color, casing) {
    if (points.length < 2) return;
    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.strokeStyle = casing;
    ctx.lineWidth = 13;
    ctx.beginPath();
    points.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p.x, p.y) : ctx.lineTo(p.x, p.y)));
    ctx.stroke();

    ctx.strokeStyle = color;
    ctx.lineWidth = 8.5;
    ctx.beginPath();
    points.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p.x, p.y) : ctx.lineTo(p.x, p.y)));
    ctx.stroke();
    ctx.restore();
  }

  function drawPill(x, y, text, bg, border, fg) {
    ctx.save();
    ctx.font = `700 11px ${cssVar("--nk-font-mono")}`;
    const padX = 8;
    const width = ctx.measureText(text).width + padX * 2;
    const height = 22;
    const rx = x - width / 2;
    const ry = y - height / 2;
    ctx.beginPath();
    ctx.roundRect(rx, ry, width, height, 8);
    ctx.fillStyle = bg;
    ctx.fill();
    ctx.strokeStyle = border;
    ctx.lineWidth = 1.2;
    ctx.stroke();
    ctx.fillStyle = fg;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(text, x, y + 0.5);
    ctx.restore();
  }

  function renderMap() {
    const w = window.innerWidth;
    const h = window.innerHeight;
    const bgMap = cssVar("--nk-bg-map");
    const roadColor = cssVar("--nk-map-road");
    const roadStroke = cssVar("--nk-map-road-stroke");
    const routeColor = cssVar("--nk-route");
    const planBColor = cssVar("--nk-plan-b");
    const dangerColor = cssVar("--nk-danger");
    const warningColor = cssVar("--nk-warning");
    const casingColor = cssVar("--nk-dot-casing");

    ctx.fillStyle = bgMap;
    ctx.fillRect(0, 0, w, h);

    // 1. Offline Warsaw OSM Roads
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.strokeStyle = roadStroke;
    ctx.lineWidth = Math.max(1.2, state.camera.pixelsPerMeter * 4.5);
    ctx.beginPath();
    for (const feature of state.roads) {
      const coords = feature.geometry.coordinates;
      if (!coords || coords.length < 2) continue;
      const p0 = project(coords[0][1], coords[0][0]);
      const p1 = project(coords[coords.length - 1][1], coords[coords.length - 1][0]);
      if ((p0.x < -80 && p1.x < -80) || (p0.x > w + 80 && p1.x > w + 80) ||
          (p0.y < -80 && p1.y < -80) || (p0.y > h + 80 && p1.y > h + 80)) {
        continue;
      }
      ctx.moveTo(p0.x, p0.y);
      for (let i = 1; i < coords.length; i++) {
        const pt = project(coords[i][1], coords[i][0]);
        ctx.lineTo(pt.x, pt.y);
      }
    }
    ctx.stroke();

    ctx.strokeStyle = roadColor;
    ctx.lineWidth = Math.max(0.8, state.camera.pixelsPerMeter * 2.8);
    ctx.stroke();

    // 2. POIs (hospitals, pharmacies, shelters, metro)
    if (state.layers.pois && state.camera.pixelsPerMeter >= 0.25) {
      const keyCategories = new Set(["hospital", "pharmacy", "shelter", "police", "fire_station", "metro_station"]);
      for (const poi of state.pois) {
        if (!keyCategories.has(poi.category)) continue;
        const p = project(poi.lat, poi.lon);
        if (p.x < -20 || p.x > w + 20 || p.y < -20 || p.y > h + 20) continue;
        ctx.beginPath();
        ctx.arc(p.x, p.y, 3.2, 0, Math.PI * 2);
        ctx.fillStyle = poi.category === "hospital" || poi.category === "pharmacy" ? routeColor : planBColor;
        ctx.fill();
      }
    }

    // 3. Blockades + Soft Danger Buffer (1x..2x)
    const blockades = state.dashboard?.blockades || [];
    for (const blk of blockades) {
      if (blk.status === "cleared") continue;
      const isConfirmed = blk.status === "confirmed";
      if (isConfirmed && !state.layers.blockades) continue;
      if (!isConfirmed && !state.layers.unverified) continue;

      let sumLat = 0, sumLon = 0, count = 0;
      const color = isConfirmed ? dangerColor : warningColor;

      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = 4.5;
      ctx.setLineDash([7, 5]);
      ctx.beginPath();
      for (const edgeId of blk.edge_ids || []) {
        const feat = state.roadsByEdgeId.get(edgeId);
        if (!feat) continue;
        const coords = feat.geometry.coordinates;
        coords.forEach((c, idx) => {
          const p = project(c[1], c[0]);
          if (idx === 0) ctx.moveTo(p.x, p.y);
          else ctx.lineTo(p.x, p.y);
          sumLat += c[1];
          sumLon += c[0];
          count += 1;
        });
      }
      ctx.stroke();
      ctx.restore();

      if (count > 0) {
        const center = project(sumLat / count, sumLon / count);
        const radiusPx = Math.max(18, (blk.radius_m || 60) * state.camera.pixelsPerMeter);
        if (isConfirmed && state.layers.buffer) {
          // Outer Soft Danger Buffer (2x radius)
          ctx.save();
          ctx.beginPath();
          ctx.arc(center.x, center.y, radiusPx * 2, 0, Math.PI * 2);
          ctx.fillStyle = color;
          ctx.globalAlpha = 0.14;
          ctx.fill();
          ctx.globalAlpha = 0.65;
          ctx.strokeStyle = color;
          ctx.lineWidth = 1.4;
          ctx.setLineDash([5, 5]);
          ctx.stroke();
          ctx.restore();
        }
        const isLight = document.documentElement.getAttribute("data-theme") === "light";
        const label = isConfirmed
          ? `${(blk.hazard_type || "BLOKADA").toUpperCase()} · ${Math.round(blk.radius_m || 50)}m`
          : `▲ UNVERIFIED #${blk.id}`;
        const pillFg = isLight ? (isConfirmed ? "#B42336" : "#8A5A00") : color;
        drawPill(
          center.x,
          center.y,
          label,
          isConfirmed ? cssVar("--nk-danger-tint") : cssVar("--nk-warning-tint"),
          color,
          pillFg
        );
      }
    }

    // 4. Active Route (Pedestrian dotted vs Vehicle solid)
    const latestRoute = state.dashboard?.latest_route;
    if (latestRoute && Array.isArray(latestRoute.coords) && latestRoute.coords.length >= 2) {
      const points = latestRoute.coords.map((c) => project(c[0], c[1]));
      if (latestRoute.mode === "foot") {
        drawDottedPedestrianRoute(points, routeColor, casingColor);
      } else {
        drawSolidVehicleRoute(points, planBColor, casingColor);
      }
      // Start & End markers
      const startPt = points[0];
      const endPt = points[points.length - 1];
      for (const [pt, fill] of [[startPt, planBColor], [endPt, routeColor]]) {
        ctx.beginPath();
        ctx.arc(pt.x, pt.y, 7, 0, Math.PI * 2);
        ctx.fillStyle = fill;
        ctx.fill();
        ctx.lineWidth = 2.5;
        ctx.strokeStyle = casingColor;
        ctx.stroke();
      }
    }

    // 5. Foto OCR R-Tree 120m localization circle
    if (state.ocrHighlight) {
      const p = project(state.ocrHighlight.lat, state.ocrHighlight.lon);
      const rPx = Math.max(24, 120 * state.camera.pixelsPerMeter);
      ctx.save();
      ctx.beginPath();
      ctx.arc(p.x, p.y, rPx, 0, Math.PI * 2);
      ctx.fillStyle = planBColor;
      ctx.globalAlpha = 0.16;
      ctx.fill();
      ctx.globalAlpha = 0.9;
      ctx.strokeStyle = planBColor;
      ctx.lineWidth = 2;
      ctx.setLineDash([6, 4]);
      ctx.stroke();
      ctx.restore();
      const isLight = document.documentElement.getAttribute("data-theme") === "light";
      drawPill(p.x, p.y - rPx - 14, `OCR R-TREE · 120m`, cssVar("--nk-plan-b-tint"), planBColor, isLight ? "#1D4ED8" : planBColor);
    }
  }

  function renderSidebarState() {
    const data = state.dashboard;
    if (!data) return;

    // Telemetry & Status Pill
    const bb = data.blackbox || { valid: true, total_entries: 0, head_hash: "genesis" };
    const shortHash = (bb.head_hash || "genesis").slice(0, 12);
    document.getElementById("tel-pois").textContent = String(data.poi_count || 0);
    document.getElementById("tel-bb").textContent = bb.valid
      ? `sha256: ${shortHash}… ✓`
      : `TAMPERED #${bb.broken_id} ✗`;

    const statusDot = document.getElementById("status-dot");
    const statusText = document.getElementById("status-text");
    statusDot.className = bb.valid ? "nk-dot-ok" : "nk-dot-bad";
    statusText.textContent = bb.valid ? "OFFLINE · OSM · SHA-256 ✓" : "BLACKBOX TAMPERED ✗";

    // Blockades list
    const blockades = (data.blockades || []).filter((b) => b.status !== "cleared");
    document.getElementById("blockades-count").textContent = String(blockades.length);
    const blkList = document.getElementById("blockades-list");
    blkList.innerHTML = "";
    if (blockades.length === 0) {
      blkList.innerHTML = `<div class="nk-muted">Brak aktywnych blokad w Warszawie.</div>`;
    } else {
      for (const blk of blockades) {
        const confirmed = blk.status === "confirmed";
        const el = document.createElement("div");
        el.className = `nk-list-item ${confirmed ? "nk-gutter-danger" : "nk-gutter-warning"}`;
        el.innerHTML = `
          <div style="display:flex;justify-content:space-between;align-items:center;">
            <strong>${escapeHtml(blk.street_name)}</strong>
            <span class="nk-badge ${confirmed ? "nk-badge-danger" : "nk-badge-warning"} nk-mono">
              ${confirmed ? `BLOKADA #${blk.id}` : `▲ ${blk.status.toUpperCase()}`}
            </span>
          </div>
          <div class="nk-muted nk-mono">${escapeHtml(blk.hazard_type)} · promień ${Math.round(blk.radius_m)}m · raporty: ${(blk.report_ids || []).join(", ")}</div>
        `;
        blkList.appendChild(el);
      }
    }

    // Black Box tab
    const bbBadge = document.getElementById("bb-status-badge");
    bbBadge.textContent = bb.valid ? "VERIFY: PASS" : `BROKEN #${bb.broken_id}`;
    bbBadge.className = `nk-badge nk-mono ${bb.valid ? "nk-badge-route" : "nk-badge-danger"}`;
    document.getElementById("bb-summary").textContent = `Łańcuch SHA-256: ${bb.total_entries} wpisów · SQLite WAL`;
    document.getElementById("bb-head").textContent = `head_hash: ${bb.head_hash || "GENESIS"}`;

    const audits = data.audit_log || [];
    document.getElementById("audit-count").textContent = String(audits.length);
    const auditList = document.getElementById("audit-list");
    auditList.innerHTML = "";
    if (audits.length === 0) {
      auditList.innerHTML = `<div class="nk-muted">Brak wpisów w audit_log.</div>`;
    } else {
      for (const entry of audits.slice(0, 30)) {
        const row = document.createElement("div");
        row.className = "nk-list-item";
        row.innerHTML = `
          <div style="display:flex;justify-content:space-between;">
            <strong class="nk-mono">#${entry.id} · ${escapeHtml(entry.action)}</strong>
            <span class="nk-muted nk-mono">${escapeHtml((entry.timestamp || "").slice(11, 19))}</span>
          </div>
          <div>${escapeHtml(entry.result_summary || "")}</div>
          <div class="nk-hash-line nk-mono">sha256: ${escapeHtml((entry.entry_hash || "").slice(0, 24))}…</div>
        `;
        auditList.appendChild(row);
      }
    }

    // Latest route from DB if user hasn't run a fresh one yet
    if (data.latest_route && !state.activeRoutePayload) {
      renderRouteCard({
        from: data.latest_route.from_label,
        to: data.latest_route.to_label,
        mode: data.latest_route.mode,
        instructions_md: data.latest_route.instructions_md,
        route_id: data.latest_route.id,
        avoided_blockades: (data.latest_route.avoided_blockade_ids || []).map((id) => ({ id })),
      });
    }
  }

  function renderRouteCard(routeData) {
    const card = document.getElementById("route-result-card");
    card.style.display = "flex";
    document.getElementById("route-print").href = routeData.route_id ? `/route/${routeData.route_id}/print` : "/route/latest/print";
    const mins = routeData.estimated_minutes != null ? `${routeData.estimated_minutes} min` : "Trasa aktywna";
    const dist = routeData.total_distance_m != null ? `${Math.round(routeData.total_distance_m)} m` : "";
    document.getElementById("route-metrics").textContent = dist ? `${mins} · ${dist}` : mins;

    const modeBadge = document.getElementById("route-mode-badge");
    const modeLabel = routeData.mode === "ambulance" ? "KARETKA" : routeData.mode === "vehicle" ? "SAMOCHÓD" : "PIESZO";
    modeBadge.textContent = modeLabel;
    modeBadge.className = `nk-badge nk-mono ${routeData.mode === "foot" ? "nk-badge-route" : "nk-badge-planb"}`;

    const fromLabel = typeof routeData.from === "object" && routeData.from ? routeData.from.label || "" : routeData.from || "";
    const toLabel =
      typeof routeData.to === "object" && routeData.to
        ? routeData.to.label || routeData.to.name || ""
        : routeData.target_poi?.name || routeData.nearest_poi?.name || routeData.to || "";
    document.getElementById("route-endpoints").textContent = `${fromLabel} → ${toLabel}`;

    const alertEl = document.getElementById("route-alert");
    const avoided = routeData.avoided_blockades || [];
    if (avoided.length > 0 || routeData.soft_danger_buffer_active) {
      const ids = avoided.map((b) => `#${b.blockade_id ?? b.id}`).join(", ");
      const buf = routeData.soft_danger_buffer_active ? " · Soft Danger Buffer (2×)" : "";
      alertEl.textContent = `Objazd aktywnych blokad ${ids}${buf}`;
      alertEl.style.display = "block";
    } else {
      alertEl.style.display = "none";
    }

    const planBEl = document.getElementById("route-planb");
    if (routeData.backup_route && state.layers.planb) {
      planBEl.innerHTML = `<span><strong>PLAN_B</strong> · ${escapeHtml(routeData.backup_route.summary_pl || "")}</span>`;
      planBEl.style.display = "flex";
    } else {
      planBEl.style.display = "none";
    }

    const stepsEl = document.getElementById("route-steps");
    stepsEl.innerHTML = "";
    const lines = (routeData.instructions_md || "")
      .split("\n")
      .map((l) => l.replace(/^\d+\.\s*/, "").trim())
      .filter(Boolean);
    lines.forEach((line, index) => {
      const li = document.createElement("li");
      li.className = "nk-step-item";
      const formatted = escapeHtml(line).replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
      li.innerHTML = `<span class="nk-step-num nk-mono">${String(index + 1).padStart(2, "0")}</span><span>${formatted}</span>`;
      stepsEl.appendChild(li);
    });
  }

  function escapeHtml(value) {
    return String(value)
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;");
  }

  async function refreshState() {
    const resp = await fetch("/api/state");
    if (!resp.ok) return;
    state.dashboard = await resp.json();
    renderSidebarState();
    renderMap();
  }

  async function initData() {
    const [roadsResp, poisResp] = await Promise.all([fetch("/api/roads"), fetch("/api/pois")]);
    if (roadsResp.ok) {
      const geo = await roadsResp.json();
      state.roads = geo.features || [];
      state.roadsByEdgeId.clear();
      for (const feat of state.roads) {
        if (feat.properties?.edge_id) state.roadsByEdgeId.set(feat.properties.edge_id, feat);
      }
    }
    if (poisResp.ok) {
      const poiData = await poisResp.json();
      state.pois = poiData.pois || [];
    }
    await refreshState();
    connectSSE();
  }

  function connectSSE() {
    const sse = new EventSource("/api/events");
    const badge = document.getElementById("sse-badge");
    sse.addEventListener("state", (event) => {
      try {
        state.dashboard = JSON.parse(event.data);
        badge.textContent = "LIVE";
        renderSidebarState();
        renderMap();
      } catch (_) {}
    });
    sse.onerror = () => {
      badge.textContent = "POLL";
    };
  }

  // UI Interactions
  document.querySelectorAll(".nk-tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".nk-tab").forEach((b) => b.classList.remove("active"));
      document.querySelectorAll(".nk-panel-view").forEach((v) => v.classList.remove("active"));
      btn.classList.add("active");
      document.getElementById(`view-${btn.dataset.tab}`).classList.add("active");
    });
  });

  document.querySelectorAll(".nk-mode-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".nk-mode-btn").forEach((b) => b.classList.remove("active"));
      btn.classList.add("active");
      state.activeMode = btn.dataset.mode;
    });
  });

  document.querySelectorAll("#hazard-chips .nk-chip").forEach((chip) => {
    chip.addEventListener("click", () => {
      document.querySelectorAll("#hazard-chips .nk-chip").forEach((c) => c.classList.remove("active"));
      chip.classList.add("active");
      state.selectedHazard = chip.dataset.hazard;
    });
  });

  document.getElementById("route-submit").addEventListener("click", async () => {
    const btn = document.getElementById("route-submit");
    const from = document.getElementById("route-from").value.trim();
    const to = document.getElementById("route-to").value.trim();
    if (!from || !to) return;
    btn.disabled = true;
    try {
      const resp = await fetch("/api/route", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ from, to, mode: state.activeMode }),
      });
      const result = await resp.json();
      if (!resp.ok || result.error || result.found === false) {
        alert(result.error || result.message || "Nie udało się wyznaczyć trasy.");
        return;
      }
      state.activeRoutePayload = result;
      renderRouteCard(result);
      await refreshState();
      if (state.dashboard?.latest_route?.coords) fitCoords(state.dashboard.latest_route.coords);
    } finally {
      btn.disabled = false;
    }
  });

  document.getElementById("report-submit").addEventListener("click", async () => {
    const street = document.getElementById("report-street").value.trim();
    const crossStreet = document.getElementById("report-cross").value.trim();
    const rawText = document.getElementById("report-text").value.trim();
    const feedback = document.getElementById("report-feedback");
    if (!street) {
      feedback.textContent = "Podaj nazwę ulicy.";
      return;
    }
    const resp = await fetch("/api/report", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        street,
        cross_street: crossStreet,
        hazard_type: state.selectedHazard,
        raw_text: rawText,
        source_tier: "citizen",
      }),
    });
    const result = await resp.json();
    if (!resp.ok || result.error) {
      feedback.textContent = `Błąd: ${result.error || "nieznany"}`;
    } else if (result.permission_required || result.saved === false) {
      feedback.textContent = `⚠️ Wymaga zatwierdzenia operatora ACP: ${result.reason || "Główna arteria wymaga potwierdzenia w JetBrains Air."}`;
    } else {
      feedback.textContent = `Zapisano meldunek (${result.blockade?.status || "confirmed"}, Blokada #${result.blockade?.id || "?"}).`;
    }
    await refreshState();
  });

  document.getElementById("photo-submit").addEventListener("click", async () => {
    const input = document.getElementById("photo-input");
    const out = document.getElementById("photo-result");
    if (!input.files || !input.files[0]) return;
    const form = new FormData();
    form.append("photo", input.files[0]);
    out.style.display = "flex";
    out.innerHTML = `<div class="nk-muted nk-mono">Uruchamianie offline Tesseract OCR…</div>`;
    const t0 = performance.now();
    const resp = await fetch("/api/photo", { method: "POST", body: form });
    const result = await resp.json();
    const elapsedMs = Math.round(performance.now() - t0);
    if (!resp.ok || result.error) {
      out.innerHTML = `<div class="nk-alert-box">${escapeHtml(result.error || "Błąd analizy zdjęcia.")}</div>`;
      return;
    }
    const clues = (result.extracted_clues?.text_clues || []).join(", ") || "brak";
    const candidates = result.location_candidates || [];
    let html = `<div class="nk-muted nk-mono">OCR (${elapsedMs}ms) · wskazówki: ${escapeHtml(clues)}</div>`;
    if (candidates.length > 0) {
      const top = candidates[0];
      state.ocrHighlight = { lat: top.lat, lon: top.lon };
      state.camera.centerLat = top.lat;
      state.camera.centerLon = top.lon;
      state.camera.pixelsPerMeter = 0.85;
      renderMap();
      html += `
        <div class="nk-list-item nk-gutter-planb">
          <strong>${escapeHtml(top.intersection || "Kandydat #1")}</strong>
          <div class="nk-muted nk-mono">R-Tree 120m · pewność ${Math.round((top.confidence ?? 0) * 100)}%</div>
          <button id="use-ocr-origin" class="nk-cta-btn" type="button">Tak, jestem tutaj → Wyznacz trasę</button>
        </div>
      `;
    } else {
      html += `<div class="nk-muted">Brak jednoznacznych kandydatów w R-Tree.</div>`;
    }
    out.innerHTML = html;
    const useBtn = document.getElementById("use-ocr-origin");
    if (useBtn && candidates[0]) {
      useBtn.addEventListener("click", () => {
        document.getElementById("route-from").value = candidates[0].intersection || "";
        document.querySelector('.nk-tab[data-tab="route"]').click();
      });
    }
  });

  // Chaos replay: feeds curated demo_reports.json through the engine one by one, so the map fills up live.
  function describeReplayOutcome(data) {
    if (data.skipped) return { cls: "nk-gutter-planb", text: `↷ ${data.reason}` };
    const result = data.result || {};
    if (data.error || result.error) return { cls: "nk-gutter-danger", text: `✗ ${data.error || result.error}` };
    if (result.permission_required) return { cls: "nk-gutter-danger", text: "⚠️ Główna arteria + 1 zgłoszenie obywatela → czeka na zgodę operatora (ACP)" };
    if (result.saved) {
      const status = result.blockade?.status || "?";
      return { cls: "nk-gutter-route", text: `✓ ${result.citation || ""} · ${String(status).toUpperCase()} · ${result.outcome || ""}` };
    }
    return { cls: "nk-gutter-danger", text: `✗ ${result.reason || "Nie zapisano"}` };
  }

  document.getElementById("demo-replay").addEventListener("click", async () => {
    const btn = document.getElementById("demo-replay");
    const feed = document.getElementById("demo-feed");
    btn.disabled = true;
    feed.innerHTML = "";
    try {
      const listResp = await fetch("/api/demo/reports");
      const list = await listResp.json();
      if (!listResp.ok) throw new Error(list.error || "Brak pliku demo_reports.json");
      for (const report of list.reports || []) {
        const row = document.createElement("div");
        row.className = "nk-list-item";
        row.innerHTML = `<div><strong class="nk-mono">#${report.id} [${escapeHtml(report.source_tier)}]</strong> ${escapeHtml(report.raw_text)}</div>
          <div class="nk-muted nk-mono">przetwarzanie…</div>`;
        feed.prepend(row);
        const resp = await fetch("/api/demo/replay", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ id: report.id }),
        });
        const outcome = describeReplayOutcome(await resp.json());
        row.classList.add(outcome.cls);
        row.lastElementChild.textContent = outcome.text;
        await refreshState();
        await new Promise((resolve) => setTimeout(resolve, 2000));
      }
    } catch (err) {
      feed.insertAdjacentHTML("afterbegin", `<div class="nk-alert-box">${escapeHtml(err.message || err)}</div>`);
    } finally {
      btn.disabled = false;
    }
  });

  // System health: local DB, engine binary and the local Ollama model (no external hosts are contacted).
  async function refreshHealth() {
    const el = document.getElementById("tel-ai");
    try {
      const health = await (await fetch("/api/health")).json();
      const ai = health.ollama || {};
      el.textContent = ai.model_ok ? `${ai.model} ✓` : ai.reachable ? `${ai.model} brak modelu ✗` : "Ollama offline ✗";
      if (!health.engine_available) el.textContent += " · silnik ✗";
    } catch (_) {
      el.textContent = "serwer ✗";
    }
  }
  refreshHealth();
  setInterval(refreshHealth, 15000);

  // Theme Toggle (V4 Islands Dark <-> V3 PyCharm Light)
  document.getElementById("theme-toggle").addEventListener("click", () => {
    const html = document.documentElement;
    const isDark = html.getAttribute("data-theme") !== "light";
    html.setAttribute("data-theme", isDark ? "light" : "dark");
    document.getElementById("theme-toggle").textContent = isDark ? "☾" : "☀";
    renderMap();
  });

  // Map Layers Popover
  const layersPopover = document.getElementById("layers-popover");
  document.getElementById("layers-btn").addEventListener("click", () => layersPopover.classList.toggle("open"));
  for (const key of Object.keys(state.layers)) {
    document.getElementById(`layer-${key}`).addEventListener("change", (e) => {
      state.layers[key] = e.target.checked;
      renderMap();
    });
  }

  // Locate & Zoom
  document.getElementById("locate-btn").addEventListener("click", () => {
    state.camera.centerLat = WARSAW_CENTER.lat;
    state.camera.centerLon = WARSAW_CENTER.lon;
    state.camera.pixelsPerMeter = 0.42;
    renderMap();
  });
  document.getElementById("zoom-in-btn").addEventListener("click", () => {
    state.camera.pixelsPerMeter = Math.min(state.camera.pixelsPerMeter * 1.35, 3.0);
    renderMap();
  });
  document.getElementById("zoom-out-btn").addEventListener("click", () => {
    state.camera.pixelsPerMeter = Math.max(state.camera.pixelsPerMeter / 1.35, 0.12);
    renderMap();
  });

  // Mobile sheet expand/collapse
  document.getElementById("sheet-handle").addEventListener("click", () => {
    document.getElementById("sidebar").classList.toggle("expanded");
  });

  // Command Bar Modal (Cmd/Ctrl+K)
  const modal = document.getElementById("command-modal");
  const cmdInput = document.getElementById("command-input");
  const cmdResults = document.getElementById("command-results");

  function openCommandBar() {
    modal.classList.add("open");
    cmdInput.value = "";
    renderCommandResults("");
    cmdInput.focus();
  }
  function closeCommandBar() {
    modal.classList.remove("open");
  }

  function renderCommandResults(query) {
    const q = query.trim().toLowerCase();
    const filtered = state.pois
      .filter((p) => !q || (p.name || "").toLowerCase().includes(q) || (p.category || "").toLowerCase().includes(q))
      .slice(0, 12);
    cmdResults.innerHTML = "";
    for (const poi of filtered) {
      const row = document.createElement("div");
      row.className = "nk-result-row";
      row.innerHTML = `<span><strong>${escapeHtml(poi.name)}</strong> <span class="nk-muted">${escapeHtml(poi.street || "")}</span></span><span class="nk-badge nk-badge-planb nk-mono">${escapeHtml(poi.category)}</span>`;
      row.addEventListener("click", () => {
        document.getElementById("route-to").value = poi.name;
        state.camera.centerLat = poi.lat;
        state.camera.centerLon = poi.lon;
        state.camera.pixelsPerMeter = 0.9;
        renderMap();
        closeCommandBar();
        document.querySelector('.nk-tab[data-tab="route"]').click();
      });
      cmdResults.appendChild(row);
    }
  }

  document.getElementById("command-trigger").addEventListener("click", openCommandBar);
  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeCommandBar();
  });
  cmdInput.addEventListener("input", () => renderCommandResults(cmdInput.value));

  document.querySelectorAll(".nk-quick-btn").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const from = document.getElementById("route-from").value.trim() || "Rondo ONZ";
      closeCommandBar();
      document.querySelector('.nk-tab[data-tab="route"]').click();
      const resp = await fetch("/api/find-nearest", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ from, category: btn.dataset.nearest, mode: state.activeMode }),
      });
      const result = await resp.json();
      if (!resp.ok || result.error || result.found === false) {
        alert(result.error || result.message || "Nie znaleziono osiągalnego obiektu.");
        return;
      }
      const destName =
        result.target_poi?.name ||
        result.nearest_poi?.name ||
        (typeof result.to === "object" && result.to ? result.to.label || result.to.name : result.to) ||
        "";
      if (destName) {
        document.getElementById("route-to").value = destName;
      }
      state.activeRoutePayload = result;
      renderRouteCard(result);
      await refreshState();
      if (state.dashboard?.latest_route?.coords) fitCoords(state.dashboard.latest_route.coords);
    });
  });

  window.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      modal.classList.contains("open") ? closeCommandBar() : openCommandBar();
    } else if (e.key === "Escape") {
      closeCommandBar();
      layersPopover.classList.remove("open");
    }
  });

  // Canvas pan & wheel zoom
  canvas.addEventListener("pointerdown", (e) => {
    state.dragging = true;
    canvas.classList.add("dragging");
    state.dragStart = {
      x: e.clientX,
      y: e.clientY,
      lat: state.camera.centerLat,
      lon: state.camera.centerLon,
    };
  });
  window.addEventListener("pointermove", (e) => {
    if (!state.dragging) return;
    const dx = e.clientX - state.dragStart.x;
    const dy = e.clientY - state.dragStart.y;
    state.camera.centerLon = state.dragStart.lon - dx / (state.camera.pixelsPerMeter * METERS_PER_DEG_LON);
    state.camera.centerLat = state.dragStart.lat + dy / (state.camera.pixelsPerMeter * METERS_PER_DEG_LAT);
    renderMap();
  });
  window.addEventListener("pointerup", () => {
    state.dragging = false;
    canvas.classList.remove("dragging");
  });
  canvas.addEventListener(
    "wheel",
    (e) => {
      e.preventDefault();
      const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
      state.camera.pixelsPerMeter = Math.min(Math.max(state.camera.pixelsPerMeter * factor, 0.12), 3.0);
      renderMap();
    },
    { passive: false }
  );

  window.addEventListener("resize", resizeCanvas);
  resizeCanvas();
  initData();
})();
