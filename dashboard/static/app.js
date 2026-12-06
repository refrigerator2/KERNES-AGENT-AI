(() => {
  "use strict";

  const WARSAW_CENTER = { lat: 52.2319, lon: 21.0067 };
  const METERS_PER_DEG_LAT = 111320;
  const METERS_PER_DEG_LON = 111320 * Math.cos((WARSAW_CENTER.lat * Math.PI) / 180);

  const state = {
    roads: [],
    roadsByEdgeId: new Map(),
    streetChains: [],
    pois: [],
    dashboard: null,
    activeMode: "foot",
    selectedHazard: "fire",
    activeRoutePayload: null,
    activeRouteId: null,
    pendingFormRoute: false,
    ocrHighlight: null,
    layers: {
      blockades: true,
      buffer: true,
      planb: true,
      unverified: true,
      pois: true,
      ambulance: false,
    },
    coverage: null,
    coverageKey: null,
    coverageLoading: false,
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

  const PHONE_LAYOUT = window.matchMedia("(max-width: 760px)");
  const REDUCED_MOTION = window.matchMedia("(prefers-reduced-motion: reduce)");

  // Middle of the map area that is not covered by the panel (left card on desktop, bottom sheet on phones).
  function viewCenter() {
    if (PHONE_LAYOUT.matches) return { x: window.innerWidth / 2, y: window.innerHeight * 0.3 };
    return { x: (408 + window.innerWidth) / 2, y: window.innerHeight / 2 };
  }

  function project(lat, lon) {
    const c = viewCenter();
    const dxMeters = (lon - state.camera.centerLon) * METERS_PER_DEG_LON;
    const dyMeters = (state.camera.centerLat - lat) * METERS_PER_DEG_LAT;
    return {
      x: c.x + dxMeters * state.camera.pixelsPerMeter,
      y: c.y + dyMeters * state.camera.pixelsPerMeter,
    };
  }

  function unproject(x, y) {
    const c = viewCenter();
    return {
      lat: state.camera.centerLat - (y - c.y) / state.camera.pixelsPerMeter / METERS_PER_DEG_LAT,
      lon: state.camera.centerLon + (x - c.x) / state.camera.pixelsPerMeter / METERS_PER_DEG_LON,
    };
  }

  // One rAF-throttled redraw path for drags, camera flights and the route reveal.
  let renderQueued = false;
  function requestRender() {
    if (renderQueued) return;
    renderQueued = true;
    requestAnimationFrame(() => {
      renderQueued = false;
      renderMap();
    });
  }

  const easeInOut = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

  function flyTo(lat, lon, pixelsPerMeter, duration = 700) {
    const target = { lat, lon, ppm: Math.min(Math.max(pixelsPerMeter, 0.08), 3.0) };
    if (REDUCED_MOTION.matches || duration <= 0) {
      state.cameraFlight = null;
      state.camera.centerLat = target.lat;
      state.camera.centerLon = target.lon;
      state.camera.pixelsPerMeter = target.ppm;
      requestRender();
      return;
    }
    state.cameraFlight = {
      from: { lat: state.camera.centerLat, lon: state.camera.centerLon, ppm: state.camera.pixelsPerMeter },
      to: target,
      start: performance.now(),
      duration,
    };
    requestRender();
  }

  function stepCameraFlight(now) {
    const flight = state.cameraFlight;
    if (!flight) return false;
    const t = Math.min((now - flight.start) / flight.duration, 1);
    const k = easeInOut(t);
    state.camera.centerLat = flight.from.lat + (flight.to.lat - flight.from.lat) * k;
    state.camera.centerLon = flight.from.lon + (flight.to.lon - flight.from.lon) * k;
    // Zoom interpolates in log space so zooming in and out feel equally fast.
    state.camera.pixelsPerMeter = Math.exp(Math.log(flight.from.ppm) + (Math.log(flight.to.ppm) - Math.log(flight.from.ppm)) * k);
    if (t >= 1) state.cameraFlight = null;
    return t < 1;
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
    const spanY = Math.max((maxLat - minLat) * METERS_PER_DEG_LAT, 300);
    const spanX = Math.max((maxLon - minLon) * METERS_PER_DEG_LON, 300);
    const phone = PHONE_LAYOUT.matches;
    const availW = Math.max(window.innerWidth - (phone ? 40 : 480), 260);
    const availH = Math.max(window.innerHeight * (phone ? 0.5 : 1) - 120, 200);
    const ppm = Math.min(Math.max(Math.min(availW / spanX, availH / spanY) * 0.8, 0.1), 1.8);
    flyTo((minLat + maxLat) / 2, (minLon + maxLon) / 2, ppm);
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
    ctx.font = `650 12px ${cssVar("--nk-font-sans")}`;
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

  // Road classes drawn minor → major, widths in real meters (Apple Maps-style hierarchy).
  // "Dojazd karetek": minutes from the nearest hospital, computed by the Rust engine (never here). Two one-hue
  // arms meet at the 8-minute EMS norm; both arms pass the dataviz validator on the light and dark map.
  const AMBULANCE_CLASSES = [
    { upTo: 3, color: "#1757ac", label: "0–2" },
    { upTo: 6, color: "#257de0", label: "3–5" },
    { upTo: 8, color: "#6aabf1", label: "6–7" },
    { upTo: 10, color: "#ec7a72", label: "8–9" },
    { upTo: 12, color: "#dc3c3d", label: "10–11" },
    { upTo: Infinity, color: "#a8201f", label: "12+" },
  ];
  const ambulanceClassOf = (minute) => AMBULANCE_CLASSES.findIndex((c) => minute < c.upTo);

  const ROAD_CLASSES = [
    { key: "path", highways: ["pedestrian"], widthM: 3.5, minPx: 0.7, fill: "--nk-map-path", casing: false, rank: -1 },
    { key: "minor", highways: ["residential", "living_street", "unclassified"], widthM: 7, minPx: 0.9, fill: "--nk-map-road-minor", casing: true, rank: 0 },
    { key: "tertiary", highways: ["tertiary"], widthM: 10, minPx: 1.3, fill: "--nk-map-road-mid", casing: true, rank: 1 },
    { key: "secondary", highways: ["secondary"], widthM: 13, minPx: 1.8, fill: "--nk-map-road-major", casing: true, rank: 2 },
    { key: "primary", highways: ["primary"], widthM: 18, minPx: 2.6, fill: "--nk-map-road-major", casing: true, rank: 3 },
  ];
  const ROAD_CLASS_BY_HIGHWAY = new Map();
  ROAD_CLASSES.forEach((cls, idx) => cls.highways.forEach((hw) => ROAD_CLASS_BY_HIGHWAY.set(hw, idx)));

  // Jakdojade-style round badges; minPpm hides dense categories until zoomed in.
  const POI_STYLE = {
    hospital: { glyph: "H", bg: "#E5484D", minPpm: 0.2, labelPpm: 0.9 },
    metro_station: { glyph: "M", bg: "#D1202F", minPpm: 0.2, labelPpm: 0.9 },
    pharmacy: { glyph: "+", bg: "#2F9E5B", minPpm: 0.55, labelPpm: 1.3 },
    police: { glyph: "P", bg: "#2563EB", minPpm: 0.45, labelPpm: 1.2 },
    fire_station: { glyph: "S", bg: "#EA580C", minPpm: 0.3, labelPpm: 1.0 },
    tram_stop: { glyph: "T", bg: "#C98A00", minPpm: 0.8, labelPpm: 1.6 },
    shelter: { glyph: "⌂", bg: "#7C5CDB", minPpm: 0.9, labelPpm: 2.0 },
    church: { glyph: "†", bg: "#8A7F76", minPpm: 1.0, labelPpm: 2.0 },
  };
  const POI_CATEGORIES = Object.keys(POI_STYLE);

  function isGenericStreetName(name) {
    return !name || name.startsWith("Droga (");
  }

  // Joins same-named edges sharing an endpoint into long polylines, so labels can follow a whole street.
  function buildStreetChains(features) {
    const byStreet = new Map();
    for (const feat of features) {
      const name = feat.properties?.street;
      const coords = feat.geometry?.coordinates;
      if (isGenericStreetName(name) || !coords || coords.length < 2) continue;
      if (!byStreet.has(name)) byStreet.set(name, []);
      byStreet.get(name).push(feat);
    }
    const key = (c) => `${c[0].toFixed(6)},${c[1].toFixed(6)}`;
    const chains = [];
    for (const [name, feats] of byStreet) {
      const byEnd = new Map();
      feats.forEach((f, idx) => {
        const cs = f.geometry.coordinates;
        for (const k of [key(cs[0]), key(cs[cs.length - 1])]) {
          if (!byEnd.has(k)) byEnd.set(k, []);
          byEnd.get(k).push(idx);
        }
      });
      const used = new Array(feats.length).fill(false);
      const takeNext = (endCoord) => {
        for (const idx of byEnd.get(key(endCoord)) || []) {
          if (used[idx]) continue;
          used[idx] = true;
          const cs = feats[idx].geometry.coordinates;
          return key(cs[0]) === key(endCoord) ? cs.slice(1) : cs.slice(0, -1).reverse();
        }
        return null;
      };
      for (let i = 0; i < feats.length; i++) {
        if (used[i]) continue;
        used[i] = true;
        let coords = feats[i].geometry.coordinates.slice();
        let rank = ROAD_CLASSES[ROAD_CLASS_BY_HIGHWAY.get(feats[i].properties.highway) ?? 1].rank;
        for (let ext; (ext = takeNext(coords[coords.length - 1])); ) coords = coords.concat(ext);
        for (let ext; (ext = takeNext(coords[0])); ) coords = ext.reverse().concat(coords);
        let minLat = Infinity, maxLat = -Infinity, minLon = Infinity, maxLon = -Infinity, lengthM = 0;
        coords.forEach((c, idx) => {
          minLat = Math.min(minLat, c[1]); maxLat = Math.max(maxLat, c[1]);
          minLon = Math.min(minLon, c[0]); maxLon = Math.max(maxLon, c[0]);
          if (idx > 0) {
            const prev = coords[idx - 1];
            lengthM += Math.hypot((c[0] - prev[0]) * METERS_PER_DEG_LON, (c[1] - prev[1]) * METERS_PER_DEG_LAT);
          }
        });
        chains.push({ name, rank, coords, lengthM, minLat, maxLat, minLon, maxLon });
      }
    }
    chains.sort((a, b) => b.rank - a.rank || b.lengthM - a.lengthM);
    return chains;
  }

  function boxesOverlap(a, b) {
    return a.x1 < b.x2 && a.x2 > b.x1 && a.y1 < b.y2 && a.y2 > b.y1;
  }

  function placeBox(placed, box) {
    for (const other of placed) if (boxesOverlap(box, other)) return false;
    placed.push(box);
    return true;
  }

  // Street name drawn letter by letter along the road, flipped so it never reads upside down.
  function drawStreetLabels(placed, w, h) {
    const ppm = state.camera.pixelsPerMeter;
    if (ppm < 0.28) return;
    const minRank = ppm >= 0.8 ? 0 : ppm >= 0.5 ? 1 : 2;
    const sans = cssVar("--nk-font-sans");
    const halo = cssVar("--nk-map-halo");
    const labelColor = cssVar("--nk-map-label");
    const labelMajor = cssVar("--nk-map-label-major");
    const topLeft = unproject(-40, -40);
    const bottomRight = unproject(w + 40, h + 40);
    let drawn = 0;

    ctx.save();
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.lineJoin = "round";
    for (const chain of state.streetChains) {
      if (drawn > 140) break;
      if (chain.rank < minRank) continue;
      if (chain.maxLat < bottomRight.lat || chain.minLat > topLeft.lat ||
          chain.maxLon < topLeft.lon || chain.minLon > bottomRight.lon) continue;

      const fontPx = chain.rank >= 2 ? 12.5 : 11.5;
      ctx.font = `${chain.rank >= 2 ? 650 : 550} ${fontPx}px ${sans}`;
      const textWidth = ctx.measureText(chain.name).width;
      const pts = chain.coords.map((c) => project(c[1], c[0]));
      const cum = [0];
      for (let i = 1; i < pts.length; i++) cum.push(cum[i - 1] + Math.hypot(pts[i].x - pts[i - 1].x, pts[i].y - pts[i - 1].y));
      const total = cum[cum.length - 1];
      if (total < textWidth + 30) continue;

      const at = (d) => {
        let i = 1;
        while (i < cum.length - 1 && cum[i] < d) i++;
        const segLen = cum[i] - cum[i - 1] || 1;
        const t = Math.min(Math.max((d - cum[i - 1]) / segLen, 0), 1);
        const a = pts[i - 1], b = pts[i];
        return { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, angle: Math.atan2(b.y - a.y, b.x - a.x) };
      };

      const repeats = Math.max(1, Math.floor(total / Math.max(textWidth + 260, 420)));
      for (let k = 0; k < repeats; k++) {
        const start = ((k + 0.5) * total) / repeats - textWidth / 2;
        const head = at(start), tail = at(start + textWidth), mid = at(start + textWidth / 2);
        if (mid.x < 0 || mid.x > w || mid.y < 0 || mid.y > h) continue;
        let bend = Math.abs(head.angle - tail.angle);
        if (bend > Math.PI) bend = 2 * Math.PI - bend;
        if (bend > 0.45) continue;
        const pad = fontPx * 0.75;
        const box = {
          x1: Math.min(head.x, tail.x) - pad, x2: Math.max(head.x, tail.x) + pad,
          y1: Math.min(head.y, tail.y) - pad, y2: Math.max(head.y, tail.y) + pad,
        };
        if (!placeBox(placed, box)) continue;

        const flipped = Math.cos(mid.angle) < 0;
        let offset = 0;
        for (const ch of chain.name) {
          const cw = ctx.measureText(ch).width;
          const d = flipped ? start + textWidth - offset - cw / 2 : start + offset + cw / 2;
          const p = at(d);
          ctx.save();
          ctx.translate(p.x, p.y);
          ctx.rotate(p.angle + (flipped ? Math.PI : 0));
          ctx.lineWidth = 3.5;
          ctx.strokeStyle = halo;
          ctx.strokeText(ch, 0, 0);
          ctx.fillStyle = chain.rank >= 2 ? labelMajor : labelColor;
          ctx.fillText(ch, 0, 0);
          ctx.restore();
          offset += cw;
        }
        drawn++;
      }
    }
    ctx.restore();
  }

  function drawPoiBadges(placed, w, h) {
    const ppm = state.camera.pixelsPerMeter;
    const sans = cssVar("--nk-font-sans");
    const halo = cssVar("--nk-map-halo");
    const labelColor = cssVar("--nk-map-label-major");
    const ring = cssVar("--nk-dot-casing");
    // OSM maps one hospital or metro station as several entrances/buildings: keep one badge per cluster.
    const minSpacingPx = 46;
    const shownByCategory = new Map();
    const labeledByName = new Map();
    for (const poi of state.pois) {
      const style = POI_STYLE[poi.category];
      if (!style || ppm < style.minPpm) continue;
      const p = project(poi.lat, poi.lon);
      if (p.x < -20 || p.x > w + 20 || p.y < -20 || p.y > h + 20) continue;
      const shown = shownByCategory.get(poi.category) || [];
      if (shown.some((q) => Math.hypot(q.x - p.x, q.y - p.y) < minSpacingPx)) continue;
      const r = ppm >= 1 ? 9 : 7.5;
      if (!placeBox(placed, { x1: p.x - r, x2: p.x + r, y1: p.y - r, y2: p.y + r })) continue;
      shown.push(p);
      shownByCategory.set(poi.category, shown);

      ctx.beginPath();
      ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
      ctx.fillStyle = style.bg;
      ctx.fill();
      ctx.lineWidth = 1.8;
      ctx.strokeStyle = ring;
      ctx.stroke();
      ctx.fillStyle = "#FFFFFF";
      ctx.font = `800 ${Math.round(r * 1.15)}px ${sans}`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(style.glyph, p.x, p.y + 0.5);

      const sameNameNearby = (labeledByName.get(poi.name) || []).some((q) => Math.hypot(q.x - p.x, q.y - p.y) < 320);
      if (ppm >= style.labelPpm && poi.name && !sameNameNearby) {
        labeledByName.set(poi.name, [...(labeledByName.get(poi.name) || []), p]);
        ctx.font = `600 11.5px ${sans}`;
        const tw = ctx.measureText(poi.name).width;
        const lx = p.x + r + 4;
        if (placeBox(placed, { x1: lx, x2: lx + tw, y1: p.y - 8, y2: p.y + 8 })) {
          ctx.textAlign = "left";
          ctx.lineJoin = "round";
          ctx.lineWidth = 3.5;
          ctx.strokeStyle = halo;
          ctx.strokeText(poi.name, lx, p.y);
          ctx.fillStyle = labelColor;
          ctx.fillText(poi.name, lx, p.y);
        }
      }
    }
  }

  function drawCallout(x, y, text, accent) {
    const sans = cssVar("--nk-font-sans");
    ctx.save();
    ctx.font = `650 12.5px ${sans}`;
    const label = text.length > 38 ? text.slice(0, 37) + "…" : text;
    const width = ctx.measureText(label).width + 26;
    const height = 26;
    const rx = x - width / 2;
    const ry = y - height;
    ctx.shadowColor = "rgba(0, 0, 0, 0.28)";
    ctx.shadowBlur = 10;
    ctx.shadowOffsetY = 2;
    ctx.beginPath();
    ctx.roundRect(rx, ry, width, height, 13);
    ctx.fillStyle = cssVar("--nk-map-callout");
    ctx.fill();
    ctx.shadowColor = "transparent";
    ctx.beginPath();
    ctx.arc(rx + 11, ry + height / 2, 3.5, 0, Math.PI * 2);
    ctx.fillStyle = accent;
    ctx.fill();
    ctx.fillStyle = cssVar("--nk-text");
    ctx.textAlign = "left";
    ctx.textBaseline = "middle";
    ctx.fillText(label, rx + 19, ry + height / 2 + 0.5);
    ctx.restore();
  }

  function drawStartMarker(pt, routeLine, label) {
    ctx.save();
    ctx.beginPath();
    ctx.arc(pt.x, pt.y, 15, 0, Math.PI * 2);
    ctx.fillStyle = routeLine;
    ctx.globalAlpha = 0.18;
    ctx.fill();
    ctx.globalAlpha = 1;
    ctx.beginPath();
    ctx.arc(pt.x, pt.y, 8, 0, Math.PI * 2);
    ctx.fillStyle = "#FFFFFF";
    ctx.fill();
    ctx.beginPath();
    ctx.arc(pt.x, pt.y, 5.5, 0, Math.PI * 2);
    ctx.fillStyle = routeLine;
    ctx.fill();
    ctx.restore();
    if (label) drawCallout(pt.x, pt.y - 18, label, routeLine);
  }

  function drawDestinationPin(pt, pinColor, label) {
    const headY = pt.y - 26;
    ctx.save();
    ctx.beginPath();
    ctx.ellipse(pt.x, pt.y, 6, 2.5, 0, 0, Math.PI * 2);
    ctx.fillStyle = "rgba(0, 0, 0, 0.3)";
    ctx.fill();
    ctx.beginPath();
    ctx.moveTo(pt.x, pt.y - 1);
    ctx.bezierCurveTo(pt.x - 4, headY + 12, pt.x - 13, headY + 6, pt.x - 13, headY);
    ctx.arc(pt.x, headY, 13, Math.PI, 0);
    ctx.bezierCurveTo(pt.x + 13, headY + 6, pt.x + 4, headY + 12, pt.x, pt.y - 1);
    ctx.closePath();
    ctx.fillStyle = pinColor;
    ctx.fill();
    ctx.lineWidth = 2;
    ctx.strokeStyle = "#FFFFFF";
    ctx.stroke();
    ctx.beginPath();
    ctx.arc(pt.x, headY, 4.5, 0, Math.PI * 2);
    ctx.fillStyle = "#FFFFFF";
    ctx.fill();
    ctx.restore();
    if (label) drawCallout(pt.x, headY - 18, label, pinColor);
  }

  function renderMap() {
    const w = window.innerWidth;
    const h = window.innerHeight;
    const bgMap = cssVar("--nk-bg-map");
    const planBColor = cssVar("--nk-plan-b");
    const dangerColor = cssVar("--nk-danger");
    const warningColor = cssVar("--nk-warning");
    const casingColor = cssVar("--nk-dot-casing");
    const routeLine = cssVar("--nk-map-route-line");
    const routeCasing = cssVar("--nk-map-route-casing");
    stepCameraFlight(performance.now());
    const ppm = state.camera.pixelsPerMeter;

    ctx.fillStyle = bgMap;
    ctx.fillRect(0, 0, w, h);

    // 1. Offline Warsaw OSM roads: one path per class, all casings first so junctions merge cleanly.
    const classPaths = ROAD_CLASSES.map(() => new Path2D());
    for (const feature of state.roads) {
      const coords = feature.geometry.coordinates;
      if (!coords || coords.length < 2) continue;
      const p0 = project(coords[0][1], coords[0][0]);
      const p1 = project(coords[coords.length - 1][1], coords[coords.length - 1][0]);
      if ((p0.x < -80 && p1.x < -80) || (p0.x > w + 80 && p1.x > w + 80) ||
          (p0.y < -80 && p1.y < -80) || (p0.y > h + 80 && p1.y > h + 80)) {
        continue;
      }
      const path = classPaths[ROAD_CLASS_BY_HIGHWAY.get(feature.properties?.highway) ?? 1];
      path.moveTo(p0.x, p0.y);
      for (let i = 1; i < coords.length; i++) {
        const pt = project(coords[i][1], coords[i][0]);
        path.lineTo(pt.x, pt.y);
      }
    }
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    const roadCasing = cssVar("--nk-map-road-casing");
    const fillWidths = ROAD_CLASSES.map((cls) => Math.max(cls.minPx, cls.widthM * ppm));
    ROAD_CLASSES.forEach((cls, idx) => {
      if (!cls.casing) return;
      ctx.strokeStyle = roadCasing;
      ctx.lineWidth = fillWidths[idx] + (fillWidths[idx] > 3 ? 2.5 : 1.2);
      ctx.stroke(classPaths[idx]);
    });
    ROAD_CLASSES.forEach((cls, idx) => {
      ctx.strokeStyle = cssVar(cls.fill);
      ctx.lineWidth = fillWidths[idx];
      ctx.stroke(classPaths[idx]);
    });

    if (state.layers.ambulance && state.coverage) drawAmbulanceCoverage(w, h);

    // Grey out everything beyond the offline extract, so empty map reads as "no data" rather than "no streets".
    if (state.dataBounds) {
      const b = state.dataBounds;
      const nw = project(b.maxLat, b.minLon);
      const se = project(b.minLat, b.maxLon);
      ctx.save();
      ctx.beginPath();
      ctx.rect(-10, -10, w + 20, h + 20);
      ctx.rect(nw.x, nw.y, se.x - nw.x, se.y - nw.y);
      ctx.fillStyle = cssVar("--nk-map-outside");
      ctx.fill("evenodd");
      ctx.restore();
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
        const isLight = document.documentElement.getAttribute("data-theme") !== "dark";
        const label = isConfirmed
          ? `${hazardName(blk.hazard_type)} · ${Math.round(blk.radius_m || 50)} m`
          : "Niepotwierdzone";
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
    const hasRoute = latestRoute && Array.isArray(latestRoute.coords) && latestRoute.coords.length >= 2;
    let routePoints = hasRoute ? latestRoute.coords.map((c) => project(c[0], c[1])) : [];
    let revealDone = true;
    let pinDrop = 0;
    if (hasRoute && state.routeReveal && state.routeReveal.routeId === latestRoute.id) {
      // New route draws itself from start to destination, then the pin drops in.
      const elapsed = performance.now() - state.routeReveal.start;
      const t = Math.min(Math.max(elapsed / 900, 0), 1);
      routePoints = truncatePath(routePoints, easeInOut(t));
      revealDone = t >= 1;
      const dropT = Math.min(Math.max((elapsed - 900) / 380, 0), 1);
      pinDrop = (1 - dropT) * (1 - dropT) * 34;
      if (dropT >= 1) state.routeReveal = null;
    }
    if (hasRoute) {
      if (state.layers.ambulance && state.coverage && routePoints.length > 1) {
        // The minute colours are blue too: a paper-coloured gap keeps the route readable on top of them.
        ctx.save();
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.strokeStyle = cssVar("--nk-surface");
        ctx.lineWidth = 19;
        ctx.beginPath();
        routePoints.forEach((pt, idx) => (idx === 0 ? ctx.moveTo(pt.x, pt.y) : ctx.lineTo(pt.x, pt.y)));
        ctx.stroke();
        ctx.restore();
      }
      if (latestRoute.mode === "foot") {
        drawDottedPedestrianRoute(routePoints, routeLine, casingColor);
      } else {
        drawSolidVehicleRoute(routePoints, routeLine, routeCasing);
      }
    }

    // POI badges, then street names in the space left over (labels stay readable on top of the route).
    const placedLabels = [];
    if (hasRoute) {
      for (const pt of [routePoints[0], routePoints[routePoints.length - 1]]) {
        placedLabels.push({ x1: pt.x - 90, x2: pt.x + 90, y1: pt.y - 80, y2: pt.y + 14 });
      }
    }
    if (state.layers.pois) drawPoiBadges(placedLabels, w, h);
    drawStreetLabels(placedLabels, w, h);

    if (hasRoute) {
      drawStartMarker(routePoints[0], routeLine, latestRoute.from_label);
      if (revealDone) {
        const end = project(latestRoute.coords.at(-1)[0], latestRoute.coords.at(-1)[1]);
        drawDestinationPin({ x: end.x, y: end.y - pinDrop }, cssVar("--nk-map-pin"), pinDrop > 0 ? "" : latestRoute.to_label);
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
      drawPill(p.x, p.y - rPx - 14, "Prawdopodobnie tutaj", cssVar("--nk-plan-b-tint"), planBColor, planBColor);
    }

    // Hovered step from the timeline: a ring that pulses once, then stays put.
    if (state.stepFocus) {
      const p = project(state.stepFocus.lat, state.stepFocus.lon);
      const t = Math.min((performance.now() - state.stepFocus.start) / 650, 1);
      const accent = routeLine;
      ctx.save();
      ctx.beginPath();
      ctx.arc(p.x, p.y, 12 + 22 * t, 0, Math.PI * 2);
      ctx.fillStyle = accent;
      ctx.globalAlpha = 0.28 * (1 - t);
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.beginPath();
      ctx.arc(p.x, p.y, 11, 0, Math.PI * 2);
      ctx.fillStyle = "#FFFFFF";
      ctx.shadowColor = "rgba(0,0,0,0.3)";
      ctx.shadowBlur = 8;
      ctx.fill();
      ctx.shadowBlur = 0;
      ctx.beginPath();
      ctx.arc(p.x, p.y, 7, 0, Math.PI * 2);
      ctx.fillStyle = accent;
      ctx.fill();
      ctx.restore();
      if (t < 1) requestRender();
    }

    if (state.cameraFlight || state.routeReveal) requestRender();
  }

  function truncatePath(points, fraction) {
    if (fraction >= 1 || points.length < 2) return points;
    let total = 0;
    for (let i = 1; i < points.length; i++) total += Math.hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y);
    let remaining = total * fraction;
    const out = [points[0]];
    for (let i = 1; i < points.length; i++) {
      const a = points[i - 1], b = points[i];
      const seg = Math.hypot(b.x - a.x, b.y - a.y);
      if (seg >= remaining) {
        const k = seg ? remaining / seg : 0;
        out.push({ x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k });
        break;
      }
      out.push(b);
      remaining -= seg;
    }
    return out.length >= 2 ? out : [points[0], points[0]];
  }

  // ---------------------------------------------------------------- panel UI

  const $ = (id) => document.getElementById(id);

  const HAZARD_NAMES = {
    fire: "Pożar",
    fallen_tree: "Drzewo na drodze",
    flood: "Zalanie",
    downed_powerline: "Zerwana linia",
    gas_leak: "Wyciek gazu",
    explosion: "Wybuch",
    chemical: "Skażenie",
  };
  const MODE_NAMES = { foot: "Pieszo", vehicle: "Samochód", ambulance: "Karetka" };

  function hazardName(type) {
    return HAZARD_NAMES[type] || (type ? String(type).replaceAll("_", " ") : "Blokada");
  }

  function drawAmbulanceCoverage(w, h) {
    const cov = state.coverage;
    const classPaths = AMBULANCE_CLASSES.map(() => new Path2D());
    const delayedPath = new Path2D();
    const cutOffPath = new Path2D();
    for (const feature of state.roads) {
      const edgeId = feature.properties?.edge_id;
      const cls = cov.classByEdge.get(edgeId);
      const cutOff = cov.cutOff.has(edgeId);
      if (cls === undefined && !cutOff) continue;
      const coords = feature.geometry.coordinates;
      if (!coords || coords.length < 2) continue;
      const p0 = project(coords[0][1], coords[0][0]);
      const p1 = project(coords[coords.length - 1][1], coords[coords.length - 1][0]);
      if ((p0.x < -80 && p1.x < -80) || (p0.x > w + 80 && p1.x > w + 80) ||
          (p0.y < -80 && p1.y < -80) || (p0.y > h + 80 && p1.y > h + 80)) {
        continue;
      }
      const paths = cutOff ? [cutOffPath] : cov.delayed.has(edgeId) ? [classPaths[cls], delayedPath] : [classPaths[cls]];
      for (const path of paths) {
        path.moveTo(p0.x, p0.y);
        for (let i = 1; i < coords.length; i++) {
          const pt = project(coords[i][1], coords[i][0]);
          path.lineTo(pt.x, pt.y);
        }
      }
    }
    const ink = cssVar("--nk-ink");
    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    // Slowed by blockades: an ink halo under the minute colour, so the change reads even within one class.
    ctx.strokeStyle = ink;
    ctx.lineWidth = 7;
    ctx.stroke(delayedPath);
    AMBULANCE_CLASSES.forEach((cls, idx) => {
      ctx.strokeStyle = cls.color;
      ctx.lineWidth = 3;
      ctx.stroke(classPaths[idx]);
    });
    ctx.strokeStyle = ink;
    ctx.lineWidth = 4;
    ctx.setLineDash([2, 5]);
    ctx.stroke(cutOffPath);
    ctx.restore();
  }

  function coverageKeyOf(dashboard) {
    return (dashboard?.blockades || [])
      .filter((b) => b.status !== "cleared")
      .map((b) => `${b.id}:${b.status}:${b.blocks_vehicle}`)
      .sort()
      .join(",");
  }

  function renderAmbulanceLegend(errorText) {
    const legend = $("ambulance-legend");
    legend.hidden = !state.layers.ambulance;
    if (legend.hidden) return;
    const cov = state.coverage;
    const note = errorText || (state.coverageLoading && !cov ? "Liczę czasy dojazdu…" :
      cov ? `${cov.hospitals} szpitali, policzone na tym komputerze` : "");
    legend.innerHTML = `<p class="legend-title">Dojazd karetki ze szpitala, min</p>
      <div class="legend-scale">${AMBULANCE_CLASSES.map((c) =>
        `<span class="legend-step${c.upTo === 10 ? " norm" : ""}"><i style="background:${c.color}"></i>${c.label}</span>`).join("")}</div>
      <p class="legend-norm">Norma: 8 min</p>
      <p class="legend-row"><i class="sw-delayed"></i>Dłużej przez blokady${cov ? ` (${cov.delayed.size})` : ""}</p>
      <p class="legend-row"><i class="sw-cutoff"></i>Odcięte przez blokady${cov ? ` (${cov.cutOff.size})` : ""}</p>
      <p class="legend-note">${escapeHtml(note)}</p>`;
  }

  async function refreshCoverage() {
    if (!state.layers.ambulance || state.coverageLoading) return;
    const key = coverageKeyOf(state.dashboard);
    if (state.coverage && key === state.coverageKey) return;
    state.coverageLoading = true;
    renderAmbulanceLegend();
    let errorText = "";
    try {
      const resp = await fetch("/api/ambulance-coverage");
      const data = await resp.json();
      if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
      const classByEdge = new Map();
      (data.edges_by_minute || []).forEach((ids, minute) => {
        const cls = ambulanceClassOf(minute);
        for (const id of ids) classByEdge.set(id, cls);
      });
      state.coverage = {
        classByEdge,
        delayed: new Set(data.delayed_edge_ids || []),
        cutOff: new Set(data.cut_off_edge_ids || []),
        hospitals: data.hospitals ?? 0,
      };
      state.coverageKey = key;
    } catch (err) {
      errorText = `Nie udało się policzyć dojazdu: ${err.message}`;
    } finally {
      state.coverageLoading = false;
    }
    renderAmbulanceLegend(errorText);
    requestRender();
    // Blockades may have changed while the engine was counting.
    if (!errorText && coverageKeyOf(state.dashboard) !== state.coverageKey) refreshCoverage();
  }

  function escapeHtml(value) {
    return String(value ?? "")
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;");
  }

  // Always escape HTML first so assistant markdown can never inject markup.
  function renderChatMarkdown(text) {
    return escapeHtml(text)
      .replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>")
      .replace(/`([^`\n]+)`/g, "<code>$1</code>");
  }

  function parseDistanceMeters(text) {
    if (!text) return 0;
    const clean = String(text).replace(/\s/g, "").replace(",", ".");
    const value = parseFloat(clean);
    if (Number.isNaN(value)) return 0;
    return /km/i.test(clean) ? value * 1000 : value;
  }

  function formatDistance(meters) {
    if (meters == null || Number.isNaN(meters)) return "";
    if (meters < 1000) return `${Math.round(meters / 5) * 5} m`;
    return `${(meters / 1000).toFixed(1).replace(".", ",")} km`;
  }

  function plural(n, one, few, many) {
    if (n === 1) return one;
    const lastTwo = n % 100, last = n % 10;
    return last >= 2 && last <= 4 && (lastTwo < 12 || lastTwo > 14) ? few : many;
  }

  function pathLengthMeters(coords) {
    let total = 0;
    for (let i = 1; i < (coords || []).length; i++) {
      total += Math.hypot(
        (coords[i][0] - coords[i - 1][0]) * METERS_PER_DEG_LAT,
        (coords[i][1] - coords[i - 1][1]) * METERS_PER_DEG_LON
      );
    }
    return total;
  }

  const TURN_ICONS = {
    straight: '<path d="M12 20V5M6.5 10.5 12 5l5.5 5.5" />',
    left: '<path d="M16 20v-6.5A4.5 4.5 0 0 0 11.5 9H5M9 5 5 9l4 4" />',
    right: '<path d="M8 20v-6.5A4.5 4.5 0 0 1 12.5 9H19M15 5l4 4-4 4" />',
    "slight-left": '<path d="M15 20v-5.5L8.5 8M8 14V7.5h6.5" />',
    "slight-right": '<path d="M9 20v-5.5L15.5 8M16 14V7.5H9.5" />',
    uturn: '<path d="M8 20V10a4 4 0 0 1 8 0v4M12.5 11l3.5 3.5 3.5-3.5" />',
    arrive: '<path d="M12 21s-6.5-6.2-6.5-11a6.5 6.5 0 0 1 13 0c0 4.8-6.5 11-6.5 11Z" /><circle cx="12" cy="10" r="2.2" class="fill" />',
  };

  function turnKind(action) {
    const a = action.toLowerCase();
    if (a.includes("zawróć")) return "uturn";
    if (a.includes("lekko w lewo")) return "slight-left";
    if (a.includes("lekko w prawo")) return "slight-right";
    if (a.includes("w lewo")) return "left";
    if (a.includes("w prawo")) return "right";
    return "straight";
  }

  function turnLabel(kind, isFirst) {
    if (isFirst) return "Ruszaj";
    return {
      straight: "Dalej prosto",
      left: "Skręć w lewo",
      right: "Skręć w prawo",
      "slight-left": "Lekko w lewo",
      "slight-right": "Lekko w prawo",
      uturn: "Zawróć",
    }[kind];
  }

  // Engine lines look like: "skręć w lewo **225 m** w **Koszykowa** (po prawej: [OSM POI #42: Koszykowa 03])".
  function parseStep(line) {
    const skipped = line.match(/^\.\.\.\s*\(\+(\d+)/);
    if (skipped) return { skipped: Number(skipped[1]) };
    const text = line.replace(/^\d+\.\s*/, "").trim();
    const m = text.match(/^(.*?)\*\*([^*]+?)\*\*\s*w\s*\*\*([^*]+)\*\*\s*(?:\((.*)\))?\s*$/);
    if (!m) return { raw: text.replace(/\*\*/g, "") };
    let landmark = "";
    let poiId = "";
    if (m[4]) {
      const poi = m[4].match(/^(.*?):\s*\[OSM POI #(\d+):\s*([^\]]+)\]/);
      if (poi) {
        landmark = `${poi[1].charAt(0).toUpperCase()}${poi[1].slice(1)}: ${poi[3]}`;
        poiId = poi[2];
      } else {
        landmark = m[4];
      }
    }
    return { action: m[1].trim(), distance: m[2].trim(), street: m[3].trim(), landmark, poiId };
  }

  function landmarkBadge(name) {
    const n = name.toLowerCase();
    if (n.includes("metr")) return ["M", "#D1202F"];
    if (n.includes("aptek")) return ["+", "#2F9E5B"];
    if (n.includes("szpital") || n.includes("med")) return ["H", "#E5484D"];
    if (n.includes("kości") || n.includes("parafia")) return ["†", "#8A7F76"];
    if (/\d{2}$/.test(n)) return ["T", "#C98A00"]; // stop codes like "Koszykowa 03"
    return ["•", ""];
  }

  function stepHtml({ cls = "", icon, distance = "", text, landmark = "", title = "", at = null, index }) {
    let chip = "";
    if (landmark) {
      const [side, ...rest] = landmark.split(": ");
      const name = rest.join(": ") || side;
      const [glyph, color] = landmarkBadge(name);
      chip = `<span class="landmark"><i${color ? ` style="background:${color}"` : ""}>${glyph}</i><span>${escapeHtml(name)}${rest.length ? `, ${escapeHtml(side.toLowerCase())}` : ""}</span></span>`;
    }
    return `<li class="tl-step ${cls}" style="--i:${index}"${at != null ? ` data-at="${Math.round(at)}" tabindex="0"` : ""}${title ? ` title="${escapeHtml(title)}"` : ""}>
      <span class="tl-node"><svg viewBox="0 0 24 24" aria-hidden="true">${TURN_ICONS[icon]}</svg></span>
      <div class="tl-body">
        ${distance ? `<div class="step-distance">${escapeHtml(distance)}</div>` : ""}
        <div class="step-text">${text}</div>
        ${chip}
      </div>
    </li>`;
  }

  function endpointLabel(value, fallback) {
    if (value && typeof value === "object") return value.label || value.name || fallback || "";
    return value || fallback || "";
  }

  function pointAlong(coords, meters) {
    if (!coords?.length) return null;
    let remaining = Math.max(meters, 0);
    for (let i = 1; i < coords.length; i++) {
      const a = coords[i - 1], b = coords[i];
      const seg = Math.hypot((b[0] - a[0]) * METERS_PER_DEG_LAT, (b[1] - a[1]) * METERS_PER_DEG_LON);
      if (seg >= remaining) {
        const k = seg ? remaining / seg : 0;
        return { lat: a[0] + (b[0] - a[0]) * k, lon: a[1] + (b[1] - a[1]) * k };
      }
      remaining -= seg;
    }
    const last = coords[coords.length - 1];
    return { lat: last[0], lon: last[1] };
  }

  // Number "rolls" up to its value, like a departure board settling.
  function countUp(el, target, decimals = 0) {
    const format = (v) => v.toFixed(decimals).replace(".", ",");
    if (REDUCED_MOTION.matches) {
      el.textContent = format(target);
      return;
    }
    const start = performance.now();
    const tick = (now) => {
      const t = Math.min((now - start) / 750, 1);
      el.textContent = format(target * (1 - Math.pow(1 - t, 3)));
      if (t < 1) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }

  function renderRouteCard(routeData) {
    const resultEl = $("route-result");
    const isNew = resultEl.hidden || state.lastCardKey !== (routeData.route_id ?? routeData.instructions_md);
    state.lastCardKey = routeData.route_id ?? routeData.instructions_md;
    resultEl.hidden = false;
    $("route-error").hidden = true;

    const toLabel = endpointLabel(routeData.to, routeData.target_poi?.name || routeData.nearest_poi?.name);
    const steps = (routeData.instructions_md || "").split("\n").map((l) => l.trim()).filter(Boolean).map(parseStep);
    const distance = routeData.total_distance_m ?? (routeData.coords ? pathLengthMeters(routeData.coords) : null);
    const minutes = routeData.estimated_minutes;

    const numberEl = $("route-time");
    if (minutes != null) {
      const arrival = new Date(Date.now() + minutes * 60000);
      $("route-time-unit").textContent = "min";
      if (isNew) countUp(numberEl, Math.max(1, Math.round(minutes)));
      $("route-meta").textContent = `${formatDistance(distance)}, na miejscu ok. ${arrival.toLocaleTimeString("pl-PL", { hour: "2-digit", minute: "2-digit" })}`;
    } else {
      const km = distance >= 1000;
      $("route-time-unit").textContent = km ? "km" : "m";
      if (isNew) countUp(numberEl, km ? distance / 1000 : Math.round(distance), km ? 1 : 0);
      $("route-meta").textContent = "Ostatnio wyznaczona trasa";
    }
    $("route-mode-label").textContent = MODE_NAMES[routeData.mode] || "Pieszo";

    const longest = [...new Set(
      steps
        .slice(1)
        .filter((s) => s.street)
        .sort((a, b) => parseDistanceMeters(b.distance) - parseDistanceMeters(a.distance))
        .map((s) => s.street)
    )].slice(0, 2);
    $("route-via").textContent = longest.length ? `Przez ${longest.join(" i ")}` : "";

    const alertEl = $("route-alert");
    const avoided = routeData.avoided_blockades || [];
    if (avoided.length > 0 || routeData.soft_danger_buffer_active) {
      const parts = [];
      if (avoided.length) {
        parts.push(
          `Omija ${avoided.length} ${plural(avoided.length, "zamkniętą drogę", "zamknięte drogi", "zamkniętych dróg")}: ` +
            avoided.map((b) => `${b.street_name ? `${b.street_name} ` : ""}#${b.blockade_id ?? b.id}`).join(", ")
        );
      }
      if (routeData.soft_danger_buffer_active) parts.push("Prowadzi z dala od strefy zagrożenia.");
      alertEl.textContent = parts.join(" ");
      alertEl.hidden = false;
    } else {
      alertEl.hidden = true;
    }

    const planB = routeData.backup_route;
    const planBEl = $("route-planb");
    if (planB && state.layers.planb) {
      const via = (planB.via_streets || []).slice(1, 3).join(" i ");
      planBEl.innerHTML = `<span class="alt-time">${Math.round(planB.estimated_minutes)}<small> min</small></span>
        <div><strong>Trasa zapasowa</strong>${formatDistance(planB.total_distance_m)}${via ? ` przez ${escapeHtml(via)}` : ""}, gdyby główną zablokowano</div>`;
      planBEl.hidden = false;
    } else {
      planBEl.hidden = true;
    }

    // Where each step starts along the route, so hovering a step can point at it on the map.
    // Steps after an elided "... (+N etapów)" line are measured back from the destination.
    const meters = steps.map((s) => parseDistanceMeters(s.distance));
    const gapIndex = steps.findIndex((s) => s.skipped);
    const starts = [];
    let acc = 0;
    steps.forEach((s, i) => {
      if (gapIndex !== -1 && i > gapIndex) return;
      starts[i] = acc;
      acc += meters[i];
    });
    if (gapIndex !== -1 && distance) {
      let back = distance;
      for (let i = steps.length - 1; i > gapIndex; i--) {
        back -= meters[i];
        starts[i] = back;
      }
    }
    state.stepStarts = { total: distance };

    let html = "";
    let index = 0;
    steps.forEach((step, i) => {
      if (step.skipped) {
        html += stepHtml({ cls: "gap", icon: "straight", text: `<span class="item-sub">i jeszcze ${step.skipped} ${plural(step.skipped, "krok", "kroki", "kroków")} po drodze</span>`, index: index++ });
      } else if (step.raw) {
        html += stepHtml({ icon: "straight", text: escapeHtml(step.raw), index: index++ });
      } else {
        const kind = turnKind(step.action);
        html += stepHtml({
          cls: i === 0 ? "start" : "",
          icon: kind,
          distance: formatDistance(meters[i]),
          text: `${turnLabel(kind, i === 0)}, <strong>${escapeHtml(step.street)}</strong>`,
          landmark: step.landmark,
          title: step.poiId ? `Źródło: OSM POI #${step.poiId}` : "",
          at: starts[i],
          index: index++,
        });
      }
    });
    if (toLabel) {
      html += stepHtml({ cls: "end", icon: "arrive", text: `Jesteś na miejscu<br /><strong>${escapeHtml(toLabel)}</strong>`, at: distance, index: index++ });
    }
    const list = $("route-steps");
    list.classList.toggle("drive", routeData.mode !== "foot");
    if (isNew || list.dataset.key !== String(state.lastCardKey)) {
      list.innerHTML = html;
      list.dataset.key = String(state.lastCardKey);
    }
  }

  function focusStep(li, fly) {
    document.querySelectorAll(".tl-step.active").forEach((el) => el.classList.remove("active"));
    const coords = state.dashboard?.latest_route?.coords;
    if (!li || li.dataset.at == null || !coords) {
      state.stepFocus = null;
      requestRender();
      return;
    }
    li.classList.add("active");
    const routeMeters = pathLengthMeters(coords);
    const scale = state.stepStarts?.total ? routeMeters / state.stepStarts.total : 1;
    const point = pointAlong(coords, Number(li.dataset.at) * scale);
    if (!point) return;
    state.stepFocus = { ...point, start: performance.now() };
    if (fly) flyTo(point.lat, point.lon, Math.max(state.camera.pixelsPerMeter, 1.1), 600);
    else requestRender();
  }

  const stepList = $("route-steps");
  stepList.addEventListener("mouseover", (e) => {
    const li = e.target.closest(".tl-step");
    if (li && !li.classList.contains("active")) focusStep(li, false);
  });
  stepList.addEventListener("mouseleave", () => focusStep(null, false));
  stepList.addEventListener("click", (e) => focusStep(e.target.closest(".tl-step"), true));
  stepList.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      focusStep(e.target.closest(".tl-step"), true);
    }
  });

  function renderSidebarState() {
    const data = state.dashboard;
    if (!data) return;

    // Closed roads
    const blockades = (data.blockades || []).filter((b) => b.status !== "cleared");
    $("blockades-count").textContent = String(blockades.length);
    $("blockades-list").innerHTML = blockades.length
      ? blockades
          .map((blk) => {
            const confirmed = blk.status === "confirmed";
            const status = confirmed ? "Zamknięta" : blk.status === "conflict" ? "Sprzeczne zgłoszenia" : "Niepotwierdzona";
            const reports = (blk.report_ids || []).length;
            return `<div class="item ${confirmed ? "danger" : "warning"}">
              <div class="item-head"><strong>${escapeHtml(blk.street_name)}</strong><span class="tag ${confirmed ? "" : "warning"}">${status}</span></div>
              <span class="item-sub">${escapeHtml(hazardName(blk.hazard_type))}, promień ${Math.round(blk.radius_m)} m, ${reports} ${plural(reports, "zgłoszenie", "zgłoszenia", "zgłoszeń")} · Blokada #${blk.id}</span>
            </div>`;
          })
          .join("")
      : `<div class="empty">Brak zamkniętych dróg. Wszystkie trasy są przejezdne.</div>`;

    // Audit trail
    const bb = data.blackbox || { valid: true, total_entries: 0, head_hash: "" };
    const banner = $("bb-banner");
    banner.className = `notice ${bb.valid ? "ok" : "bad"}`;
    $("bb-status").textContent = bb.valid ? "Rejestr nienaruszony" : `Rejestr zmieniony ręcznie przy wpisie #${bb.broken_id}`;
    $("bb-summary").textContent = `${bb.total_entries} ${plural(bb.total_entries, "wpis", "wpisy", "wpisów")}, każdy podpisany sumą kontrolną poprzedniego (SHA-256)`;
    $("bb-summary").className = "sub";
    $("bb-head").textContent = bb.head_hash ? `Ostatnia suma: ${bb.head_hash}` : "";

    const audits = data.audit_log || [];
    $("audit-count").textContent = String(audits.length);
    $("audit-list").innerHTML = audits.length
      ? audits
          .slice(0, 30)
          .map(
            (entry) => `<div class="item">
              <div class="item-head"><strong>${escapeHtml(entry.action)}</strong><span class="item-sub">${escapeHtml((entry.timestamp || "").slice(11, 16))}</span></div>
              <span class="item-sub">${escapeHtml(entry.result_summary || "")}</span>
            </div>`
          )
          .join("")
      : `<div class="empty">Nic się jeszcze nie wydarzyło.</div>`;

    if (data.latest_route && !state.activeRoutePayload) {
      renderRouteCard({
        route_id: data.latest_route.id,
        from: data.latest_route.from_label,
        to: data.latest_route.to_label,
        mode: data.latest_route.mode,
        instructions_md: data.latest_route.instructions_md,
        coords: data.latest_route.coords,
        avoided_blockades: (data.latest_route.avoided_blockade_ids || []).map((id) => ({ id })),
      });
    }
  }

  function noteNewRoute() {
    const route = state.dashboard?.latest_route;
    if (!route?.coords) return;
    if (!REDUCED_MOTION.matches) state.routeReveal = { routeId: route.id, start: performance.now() + 250 };
    fitCoords(route.coords);
  }

  // Keeps the Trasa card in sync when a newer route arrives from Chat or an external ACP client.
  function applyDashboardState(nextDashboard, { preserveActiveRoute = false, fromSSE = false } = {}) {
    const prevRouteId = state.dashboard?.latest_route?.id ?? null;
    const nextRouteId = nextDashboard?.latest_route?.id ?? null;
    state.dashboard = nextDashboard;

    if (preserveActiveRoute) {
      state.activeRouteId = nextRouteId;
    } else if (nextRouteId !== null && nextRouteId !== prevRouteId && !state.pendingFormRoute) {
      if (state.activeRoutePayload && state.activeRouteId !== nextRouteId) {
        state.activeRoutePayload = null;
        state.activeRouteId = null;
      }
    }

    renderSidebarState();
    requestRender();
    refreshCoverage();

    if (fromSSE && prevRouteId !== null && nextRouteId !== null && nextRouteId !== prevRouteId && !state.pendingFormRoute) {
      noteNewRoute();
    }
  }

  async function refreshState(opts) {
    const resp = await fetch("/api/state");
    if (!resp.ok) return;
    applyDashboardState(await resp.json(), opts);
  }

  function fillDestinationSuggestions() {
    const places = new Map();
    for (const chain of state.streetChains) places.set(chain.name, null);
    for (const poi of state.pois) {
      if (poi.name && !places.has(poi.name) && !/^(Stacja metra|Punkt orientacyjny)$/.test(poi.name)) places.set(poi.name, poi.category);
    }
    state.places = [...places].map(([name, category]) => ({ name, category, key: foldText(name) }));
  }

  // "Świętokrzyska" matches "swietokrz": lower case, no Polish diacritics.
  function foldText(text) {
    return text.toLowerCase().replace(/ł/g, "l").normalize("NFD").replace(/\p{Diacritic}/gu, "");
  }

  async function initData() {
    try {
      // One request per map category: the unfiltered /api/pois stops at 200 rows, which left most of the map empty.
      const [roadsResp, ...poiResps] = await Promise.all([
        fetch("/api/roads"),
        ...POI_CATEGORIES.map((category) => fetch(`/api/pois?category=${category}&limit=2000`)),
      ]);
      if (roadsResp.ok) {
        const geo = await roadsResp.json();
        state.roads = geo.features || [];
        state.roadsByEdgeId.clear();
        let minLat = Infinity, maxLat = -Infinity, minLon = Infinity, maxLon = -Infinity;
        for (const feat of state.roads) {
          if (feat.properties?.edge_id) state.roadsByEdgeId.set(feat.properties.edge_id, feat);
          for (const c of feat.geometry?.coordinates || []) {
            if (c[1] < minLat) minLat = c[1];
            if (c[1] > maxLat) maxLat = c[1];
            if (c[0] < minLon) minLon = c[0];
            if (c[0] > maxLon) maxLon = c[0];
          }
        }
        if (state.roads.length) state.dataBounds = { minLat, maxLat, minLon, maxLon };
        state.streetChains = buildStreetChains(state.roads);
      }
      state.pois = [];
      for (const resp of poiResps) {
        if (resp.ok) state.pois.push(...((await resp.json()).pois || []));
      }
      fillDestinationSuggestions();
      await refreshState();
      noteNewRoute();
      refreshHealth(); // update POI count immediately instead of waiting 15s for the next poll
    } catch (_) {
      setConnection(false, "Brak połączenia z serwerem mapy");
    } finally {
      connectSSE();
    }
  }

  function setConnection(ok, text) {
    const el = $("offline-status");
    el.classList.toggle("bad", !ok);
    el.lastChild.textContent = text;
  }

  function connectSSE() {
    const sse = new EventSource("/api/events");
    sse.addEventListener("state", (event) => {
      try {
        setConnection(true, "Działa bez internetu");
        applyDashboardState(JSON.parse(event.data), { fromSSE: true });
      } catch (_) {}
    });
    sse.onerror = () => setConnection(false, "Brak połączenia z serwerem mapy");
  }

  // Tabs
  const tabButtons = [...document.querySelectorAll(".tab")];
  tabButtons.forEach((btn, idx) => {
    btn.addEventListener("click", () => selectTab(btn.dataset.tab));
    btn.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
      e.preventDefault();
      const next = tabButtons[(idx + (e.key === "ArrowRight" ? 1 : -1) + tabButtons.length) % tabButtons.length];
      selectTab(next.dataset.tab);
      next.focus();
    });
  });

  function placeTabThumb() {
    const active = document.querySelector(".tab.active");
    const thumb = document.querySelector(".tab-thumb");
    if (!active || !thumb) return;
    thumb.style.width = `${active.offsetWidth}px`;
    thumb.style.transform = `translateX(${active.offsetLeft}px)`;
  }

  function selectTab(name) {
    document.querySelectorAll(".tab").forEach((b) => {
      b.classList.toggle("active", b.dataset.tab === name);
      b.setAttribute("aria-selected", String(b.dataset.tab === name));
    });
    document.querySelectorAll(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${name}`));
    document.querySelector(".panel-body").scrollTop = 0;
    placeTabThumb();
  }

  // Travel mode
  const modeButtons = [...document.querySelectorAll(".mode-btn")];
  modeButtons.forEach((btn, idx) => {
    btn.addEventListener("click", () => {
      modeButtons.forEach((b) => {
        b.classList.toggle("active", b === btn);
        b.setAttribute("aria-checked", String(b === btn));
      });
      document.querySelector(".seg-thumb").style.transform = `translateX(${idx * 100}%)`;
      state.activeMode = btn.dataset.mode;
      // A route is on screen: recompute it for the new mode with the same button that produced it.
      if (state.activeRoutePayload && state.lastRouteButton && !state.lastRouteButton.disabled) state.lastRouteButton.click();
    });
  });

  $("swap-btn").addEventListener("click", () => {
    const from = $("route-from"), to = $("route-to");
    [from.value, to.value] = [to.value, from.value];
    $("swap-btn").classList.toggle("spin");
  });

  function showRouteError(message) {
    const el = $("route-error");
    el.textContent = message;
    el.hidden = false;
  }

  async function runRouteRequest(url, body, button) {
    $("route-error").hidden = true;
    button.disabled = true;
    button.classList.add("loading");
    state.pendingFormRoute = true;
    focusStep(null, false);
    try {
      const resp = await fetch(url, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      const result = await resp.json();
      if (!resp.ok || result.error || result.found === false) {
        showRouteError(result.message || result.error || "Nie udało się wyznaczyć trasy. Sprawdź nazwy miejsc.");
        return null;
      }
      state.activeRoutePayload = result;
      state.activeRouteId = result.route_id ?? null;
      state.lastRouteButton = button;
      renderRouteCard(result);
      await refreshState({ preserveActiveRoute: true });
      noteNewRoute();
      if (PHONE_LAYOUT.matches) {
        $("panel").classList.add("expanded");
        $("sheet-handle").setAttribute("aria-expanded", "true");
      }
      return result;
    } catch (_) {
      showRouteError("Serwer mapy nie odpowiada. Sprawdź, czy dashboard działa.");
      return null;
    } finally {
      state.pendingFormRoute = false;
      button.disabled = false;
      button.classList.remove("loading");
    }
  }

  $("route-submit").addEventListener("click", () => {
    const from = $("route-from").value.trim();
    const to = $("route-to").value.trim();
    if (!from || !to) {
      showRouteError(!from ? "Wpisz, skąd ruszasz." : "Wpisz, dokąd chcesz dojść.");
      return;
    }
    runRouteRequest("/api/route", { from, to, mode: state.activeMode }, $("route-submit"));
  });

  for (const input of [$("route-from"), $("route-to")]) {
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") $("route-submit").click();
    });
  }

  document.querySelectorAll("[data-nearest]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const from = $("route-from").value.trim();
      if (!from) {
        showRouteError("Najpierw wpisz, gdzie jesteś.");
        return;
      }
      const result = await runRouteRequest("/api/find-nearest", { from, category: btn.dataset.nearest, mode: state.activeMode }, btn);
      if (result) $("route-to").value = endpointLabel(result.to, result.target_poi?.name || result.nearest_poi?.name);
    });
  });

  // Hazard report
  document.querySelectorAll("#hazard-chips .hazard").forEach((chip) => {
    chip.addEventListener("click", () => {
      document.querySelectorAll("#hazard-chips .hazard").forEach((c) => {
        c.classList.toggle("active", c === chip);
        c.setAttribute("aria-checked", String(c === chip));
      });
      state.selectedHazard = chip.dataset.hazard;
    });
  });

  $("report-submit").addEventListener("click", async () => {
    const street = $("report-street").value.trim();
    const feedback = $("report-feedback");
    if (!street) {
      feedback.textContent = "Wpisz nazwę ulicy, na której jest zagrożenie.";
      return;
    }
    const button = $("report-submit");
    button.disabled = true;
    button.classList.add("loading");
    try {
      const resp = await fetch("/api/report", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          street,
          cross_street: $("report-cross").value.trim(),
          hazard_type: state.selectedHazard,
          raw_text: $("report-text").value.trim(),
          source_tier: "citizen",
        }),
      });
      const result = await resp.json();
      if (!resp.ok || result.error) {
        feedback.textContent = `Nie zapisano: ${result.error || "nieznany błąd"}.`;
      } else if (result.permission_required || result.saved === false) {
        feedback.textContent = `Czeka na zatwierdzenie dyspozytora. ${result.reason || "To główna arteria, więc jedno zgłoszenie nie wystarczy, by ją zamknąć."}` +
          (result.ambulance_impact_pl ? `\n\nSkutki dla karetek: ${result.ambulance_impact_pl}` : "");
      } else {
        feedback.textContent = `Zgłoszenie przyjęte. Blokada #${result.blockade?.id ?? "?"} jest już na mapie i trasy ją omijają.`;
        $("report-text").value = "";
      }
      await refreshState();
    } catch (_) {
      feedback.textContent = "Serwer mapy nie odpowiada. Spróbuj ponownie.";
    } finally {
      button.disabled = false;
      button.classList.remove("loading");
    }
  });

  // Locate from a photo
  $("photo-input").addEventListener("change", () => {
    const file = $("photo-input").files?.[0];
    $("photo-name").textContent = file ? file.name : "Wybierz zdjęcie";
    $("photo-input").closest(".dropzone").classList.toggle("has-file", Boolean(file));
    $("photo-submit").disabled = !file;
  });

  $("photo-submit").addEventListener("click", async () => {
    const file = $("photo-input").files?.[0];
    if (!file) return;
    const out = $("photo-result");
    const button = $("photo-submit");
    const form = new FormData();
    form.append("photo", file);
    button.disabled = true;
    button.classList.add("loading");
    out.innerHTML = "";
    try {
      const resp = await fetch("/api/photo", { method: "POST", body: form });
      const result = await resp.json();
      if (!resp.ok || result.error) {
        out.innerHTML = `<p class="inline-error">${escapeHtml(result.error || "Nie udało się przeanalizować zdjęcia.")}</p>`;
        return;
      }
      const clues = result.extracted_clues?.text_clues || [];
      const candidates = (result.location_candidates || []).slice(0, 3);
      let html = clues.length
        ? `<p class="hint">Odczytany napis: <strong>${escapeHtml(clues[0])}</strong></p>`
        : `<p class="hint">Na zdjęciu nie widać czytelnego napisu.</p>`;
      if (!candidates.length) {
        html += `<div class="empty">Nie znaleźliśmy tego miejsca. Spróbuj zdjęcia z wyraźną tabliczką ulicy albo wpisz, co widzisz, w polu „Skąd?”.</div>`;
      }
      candidates.forEach((c, idx) => {
        html += `<div class="candidate">
          <div>
            <strong>${escapeHtml(c.intersection || "Nieznane skrzyżowanie")}</strong>
            <div class="item-sub">${idx === 0 ? "Najbardziej prawdopodobne" : "Inna możliwość"}${(c.distinguishing_landmarks || []).length ? `. W pobliżu: ${escapeHtml(c.distinguishing_landmarks.slice(0, 2).map((l) => l.replace(/^\[OSM POI #\d+:\s*/, "").replace(/\s*\([^)]*\)\]$|\]$/g, "")).join(", "))}` : ""}</div>
          </div>
          <button class="${idx === 0 ? "primary-btn" : "secondary-btn"}" type="button" data-candidate="${idx}">Tak, jestem tutaj</button>
        </div>`;
      });
      out.innerHTML = html;
      if (candidates[0]) {
        state.ocrHighlight = { lat: candidates[0].lat, lon: candidates[0].lon };
        flyTo(candidates[0].lat, candidates[0].lon, 0.85);
      }
      out.querySelectorAll("[data-candidate]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const c = candidates[Number(btn.dataset.candidate)];
          state.ocrHighlight = { lat: c.lat, lon: c.lon };
          $("route-from").value = c.intersection || "";
          selectTab("route");
          $("route-to").focus();
          flyTo(c.lat, c.lon, 0.85);
        });
      });
    } catch (_) {
      out.innerHTML = `<p class="inline-error">Serwer mapy nie odpowiada.</p>`;
    } finally {
      button.disabled = false;
      button.classList.remove("loading");
    }
  });

  // Place suggestions under street/place inputs (replaces the unstyled native <datalist>).
  const suggestList = $("suggest-list");
  const suggest = { input: null, items: [], active: -1 };

  function closeSuggest() {
    suggestList.hidden = true;
    suggest.input?.setAttribute("aria-expanded", "false");
    suggest.input?.removeAttribute("aria-activedescendant");
    suggest.items = [];
    suggest.active = -1;
  }

  function highlightMatch(name, query) {
    const at = foldText(name).indexOf(query);
    if (at < 0 || name.length !== foldText(name).length) return escapeHtml(name);
    return `${escapeHtml(name.slice(0, at))}<mark>${escapeHtml(name.slice(at, at + query.length))}</mark>${escapeHtml(name.slice(at + query.length))}`;
  }

  function setSuggestActive(index) {
    suggest.active = index;
    [...suggestList.children].forEach((li, i) => li.classList.toggle("active", i === index));
    if (index >= 0) {
      suggest.input.setAttribute("aria-activedescendant", `suggest-${index}`);
      suggestList.children[index].scrollIntoView({ block: "nearest" });
    } else {
      suggest.input.removeAttribute("aria-activedescendant");
    }
  }

  function openSuggest(input) {
    const query = foldText(input.value.trim());
    if (!query || !state.places?.length) return closeSuggest();
    const starts = [], words = [], contains = [];
    for (const place of state.places) {
      const at = place.key.indexOf(query);
      if (at === 0) starts.push(place);
      else if (at > 0 && place.key[at - 1] === " ") words.push(place);
      else if (at > 0) contains.push(place);
    }
    const byName = (a, b) => a.name.length - b.name.length || a.name.localeCompare(b.name, "pl");
    const items = [...starts.sort(byName), ...words.sort(byName), ...contains.sort(byName)]
      .filter((place) => place.key !== query)
      .slice(0, 8);
    if (!items.length) return closeSuggest();

    suggest.input = input;
    suggest.items = items;
    suggestList.innerHTML = items.map((place, i) => {
      const style = POI_STYLE[place.category];
      const icon = style
        ? `<i class="poi-dot" style="--c:${style.bg}">${style.glyph}</i>`
        : `<i class="street-icon"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 3 5 21M16 3l3 18M12 4v3M12 10.5v3M12 17v3" /></svg></i>`;
      return `<li id="suggest-${i}" role="option" aria-selected="false">${icon}<span>${highlightMatch(place.name, query)}</span><small>${style ? "Miejsce" : "Ulica"}</small></li>`;
    }).join("");
    const box = input.getBoundingClientRect();
    const width = Math.min(Math.max(box.width, 240), window.innerWidth - 16);
    const left = Math.min(Math.max(box.left, 8), window.innerWidth - width - 8);
    suggestList.style.left = `${left}px`;
    suggestList.style.width = `${width}px`;
    suggestList.hidden = false;
    const roomBelow = window.innerHeight - box.bottom - 12;
    const dropHeight = Math.min(suggestList.scrollHeight || 220, 360);
    if (roomBelow < 150 && box.top > roomBelow) {
      suggestList.style.top = `${Math.max(8, box.top - Math.min(dropHeight, box.top - 12) - 6)}px`;
    } else {
      suggestList.style.top = `${box.bottom + 6}px`;
    }
    input.setAttribute("aria-expanded", "true");
    setSuggestActive(-1);
  }

  function pickSuggestion(index) {
    const place = suggest.items[index];
    if (!place) return;
    suggest.input.value = place.name;
    closeSuggest();
  }

  document.querySelectorAll("[data-suggest]").forEach((input) => {
    input.setAttribute("role", "combobox");
    input.setAttribute("aria-autocomplete", "list");
    input.setAttribute("aria-controls", "suggest-list");
    input.setAttribute("aria-expanded", "false");
    input.addEventListener("input", () => openSuggest(input));
    input.addEventListener("blur", closeSuggest);
    // Capture phase: Enter picks a suggestion instead of also submitting the route.
    input.addEventListener("keydown", (e) => {
      if (suggestList.hidden || suggest.input !== input) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const last = suggest.items.length - 1;
        const next = suggest.active + (e.key === "ArrowDown" ? 1 : -1);
        setSuggestActive(next > last ? 0 : next < 0 ? last : next);
      } else if (e.key === "Enter" && suggest.active >= 0) {
        e.preventDefault();
        e.stopImmediatePropagation();
        pickSuggestion(suggest.active);
      } else if (e.key === "Escape") {
        e.stopPropagation();
        closeSuggest();
      }
    }, true);
  });
  suggestList.addEventListener("mousedown", (e) => e.preventDefault()); // keep focus in the input
  suggestList.addEventListener("click", (e) => {
    const li = e.target.closest("li");
    if (li) pickSuggestion([...suggestList.children].indexOf(li));
  });
  document.querySelector(".panel-body").addEventListener("scroll", closeSuggest, { passive: true });
  window.addEventListener("resize", closeSuggest);

  // Chat with the offline agent (agent/acp_agent.py, bridged by the Go server over ACP).
  const TOOL_LABELS = {
    geocode: "Szukam adresu",
    locate_by_clues: "Ustalam, gdzie jesteś",
    analyze_photo: "Czytam zdjęcie",
    route: "Liczę trasę",
    find_nearest: "Szukam najbliższego miejsca",
    enrich_route_with_landmarks: "Dodaję punkty orientacyjne",
    check_conflicts: "Sprawdzam inne zgłoszenia",
    list_blockades: "Sprawdzam zamknięte drogi",
    verify_blackbox: "Sprawdzam rejestr",
    add_blockade: "Zamknięcie drogi",
    clear_blockade: "Otwarcie drogi",
    resolve_conflict: "Rozstrzygnięcie sprzecznych zgłoszeń",
  };
  const chat = { sessionId: null, busy: false, photo: null, recorder: null };
  const chatLog = $("chat-log");

  function chatScroll() {
    const body = document.querySelector(".panel-body");
    body.scrollTop = body.scrollHeight;
  }

  function chatBubble(cls, text) {
    const el = document.createElement("div");
    el.className = `msg ${cls}`;
    el.textContent = text;
    chatLog.append(el);
    chatScroll();
    return el;
  }

  // Finds the first {lat, lon} in a tool result, e.g. the top location candidate.
  function firstPoint(value, depth = 0) {
    if (!value || typeof value !== "object" || depth > 4) return null;
    if (typeof value.lat === "number" && typeof value.lon === "number") return value;
    for (const child of Object.values(value)) {
      const found = firstPoint(child, depth + 1);
      if (found) return found;
    }
    return null;
  }

  async function showToolResultOnMap(name, output) {
    if (name === "route" || name === "find_nearest") {
      state.activeRoutePayload = null;
      state.activeRouteId = null;
      await refreshState();
      noteNewRoute();
      return;
    }
    if (["add_blockade", "clear_blockade", "resolve_conflict"].includes(name)) {
      await refreshState();
      return;
    }
    let data = output;
    try {
      if (typeof data === "string") data = JSON.parse(data);
    } catch (_) {
      return;
    }
    const point = firstPoint(data);
    if (point && ["locate_by_clues", "analyze_photo", "geocode"].includes(name)) {
      state.ocrHighlight = { lat: point.lat, lon: point.lon };
      flyTo(point.lat, point.lon, 0.85);
    }
  }

  const SEVERITY_NAMES = { low: "Niska", medium: "Średnia", high: "Wysoka", critical: "Krytyczna" };
  const SOURCE_TIER_NAMES = {
    official: "Służby",
    responder: "Ratownik",
    operator: "Dyspozytor",
    citizen: "Zgłoszenie mieszkańca",
  };
  const DECISION_NAMES = { confirm: "Potwierdź blokadę", clear: "Otwórz drogę" };

  function parsePermissionArgs(event, rawArgsText) {
    if (event.args && typeof event.args === "object") return event.args;
    if (!rawArgsText) return null;
    try {
      const parsed = JSON.parse(rawArgsText);
      return parsed && typeof parsed === "object" ? parsed : null;
    } catch (_) {
      return null;
    }
  }

  function permissionSummaryRows(name, args) {
    if (!args) return [];
    const rows = [];
    if (args.street) {
      const place = args.cross_street ? `${args.street} / ${args.cross_street}` : args.street;
      rows.push(["Ulica", place]);
    }
    if (args.blockade_id != null) rows.push(["Blokada", `#${args.blockade_id}`]);
    if (args.hazard_type) rows.push(["Zagrożenie", hazardName(args.hazard_type)]);
    if (args.decision) rows.push(["Decyzja", DECISION_NAMES[args.decision] || args.decision]);
    if (args.severity || args.radius_m != null) {
      const parts = [];
      if (args.severity) parts.push(SEVERITY_NAMES[args.severity] || args.severity);
      if (args.radius_m != null) parts.push(`promień ${Math.round(Number(args.radius_m))} m`);
      rows.push(["Skala", parts.join(" · ")]);
    }
    if (typeof args.blocks_foot === "boolean" || typeof args.blocks_vehicle === "boolean") {
      const blocked = [];
      if (args.blocks_foot !== false) blocked.push("pieszych");
      if (args.blocks_vehicle !== false) blocked.push("pojazdy");
      if (blocked.length) rows.push(["Blokuje", blocked.join(" i ")]);
    }
    if (args.source_tier) rows.push(["Źródło", SOURCE_TIER_NAMES[args.source_tier] || args.source_tier]);
    if (args.reason) rows.push(["Powód", String(args.reason)]);
    if (args.raw_text && name === "add_blockade") {
      const desc = String(args.raw_text).trim();
      rows.push(["Opis", desc.length > 140 ? desc.slice(0, 139) + "…" : desc]);
    }
    return rows;
  }

  function permissionCard(event) {
    const [name, ...rest] = (event.title || "").split(" ");
    const rawArgsText = rest.join(" ").trim();
    const args = parsePermissionArgs(event, rawArgsText);
    const rows = permissionSummaryRows(name, args);
    const rawJson = args ? JSON.stringify(args, null, 2) : rawArgsText;
    const summaryHtml = rows.length
      ? `<dl class="permission-summary">${rows
          .map(([k, v]) => `<dt>${escapeHtml(k)}</dt><dd>${escapeHtml(v)}</dd>`)
          .join("")}</dl>`
      : "";
    const detailsHtml = rawJson
      ? `<details class="permission-raw"><summary>Szczegóły techniczne (JSON)</summary><code>${escapeHtml(rawJson)}</code></details>`
      : "";

    const card = document.createElement("div");
    card.className = "permission-card";
    card.innerHTML = `<strong>Asystent chce zmienić mapę: ${escapeHtml(TOOL_LABELS[name] || name)}</strong>
      ${summaryHtml}
      ${event.impact ? `<p class="impact">${escapeHtml(event.impact)}</p>` : ""}
      ${detailsHtml}
      <div class="button-row">
        <button class="primary-btn" type="button" data-allow="true">Zatwierdź</button>
        <button class="secondary-btn" type="button" data-allow="false">Odrzuć</button>
      </div>`;
    card.querySelectorAll("[data-allow]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const allow = btn.dataset.allow === "true";
        const row = card.querySelector(".button-row");
        row.innerHTML = `<span class="hint">${allow ? "Zatwierdzono" : "Odrzucono"}</span>`;
        try {
          const resp = await fetch("/api/chat/permission", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ id: event.id, allow }),
          });
          if (!resp.ok) row.innerHTML = `<span class="hint">Prośba wygasła.</span>`;
        } catch (_) {
          row.innerHTML = `<span class="hint">Serwer mapy nie odpowiada.</span>`;
        }
      });
    });
    chatLog.append(card);
    chatScroll();
  }

  function fileToBase64(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result).split(",", 2)[1] || "");
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(blob);
    });
  }

  function setChatBusy(busy) {
    chat.busy = busy;
    $("chat-send").disabled = busy;
    $("chat-mic").disabled = busy;
  }

  async function sendChat({ text = "", audio = null }) {
    if (chat.busy) return;
    const photo = chat.photo;
    if (!text && !audio && !photo) return;
    $("chat-suggestions").hidden = true;

    const mine = chatBubble("user", "");
    if (photo) {
      const img = document.createElement("img");
      img.src = URL.createObjectURL(photo);
      img.onload = () => URL.revokeObjectURL(img.src);
      img.alt = "Wysłane zdjęcie";
      mine.append(img);
    }
    mine.append(document.createTextNode(text || (audio ? "🎤 Wiadomość głosowa" : "")));
    chat.photo = null;
    $("chat-attachment").hidden = true;
    $("chat-photo").value = "";

    setChatBusy(true);
    let answer = chatBubble("agent typing", "");
    const tools = new Map();
    try {
      const body = { session_id: chat.sessionId, text };
      if (photo) body.image = { mime_type: photo.type, data: await fileToBase64(photo) };
      if (audio) body.audio = { mime_type: audio.type, data: await fileToBase64(audio) };
      const resp = await fetch("/api/chat", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!resp.ok) {
        const err = await resp.json().catch(() => ({}));
        throw new Error(err.error || "Asystent nie odpowiada.");
      }
      const reader = resp.body.getReader();
      const decoder = new TextDecoder();
      let buffered = "";
      const handleEventLine = (line) => {
        if (!line.trim()) return;
        const event = JSON.parse(line);
        if (event.type === "session") {
          chat.sessionId = event.session_id;
        } else if (event.type === "message") {
          answer.classList.remove("typing");
          answer._raw = (answer._raw || "") + event.text;
          answer.innerHTML = renderChatMarkdown(answer._raw);
        } else if (event.type === "tool") {
          let tool = tools.get(event.id);
          if (!tool) {
            const name = (event.title || "").split(" ")[0];
            tool = { name, el: document.createElement("div") };
            tool.el.className = "tool-line";
            tool.el.textContent = TOOL_LABELS[name] || name;
            chatLog.insertBefore(tool.el, answer);
            tools.set(event.id, tool);
          }
          tool.el.classList.toggle("completed", event.status === "completed");
          tool.el.classList.toggle("failed", event.status === "failed");
          if (event.status === "completed") showToolResultOnMap(tool.name, event.output);
        } else if (event.type === "permission") {
          if (!(answer._raw || answer.textContent)) answer.remove(); else answer.classList.remove("typing");
          permissionCard(event);
          answer = chatBubble("agent typing", ""); // the answer continues after the operator decides
        } else if (event.type === "error") {
          throw new Error(event.error);
        }
        chatScroll();
      };
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffered += decoder.decode(value, { stream: true });
        const lines = buffered.split("\n");
        buffered = lines.pop();
        for (const line of lines) handleEventLine(line);
      }
      if (buffered.trim()) handleEventLine(buffered);
    } catch (error) {
      chatBubble("error", error.message || "Asystent nie odpowiada.");
    } finally {
      if (!(answer._raw || answer.textContent)) answer.remove();
      answer.classList.remove("typing");
      setChatBusy(false);
    }
  }

  $("chat-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const input = $("chat-input");
    const text = input.value.trim();
    if (chat.busy || (!text && !chat.photo)) return;
    input.value = "";
    input.style.height = "";
    sendChat({ text });
  });

  $("chat-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      $("chat-form").requestSubmit();
    }
  });

  $("chat-input").addEventListener("input", (e) => {
    e.target.style.height = "";
    e.target.style.height = `${Math.min(e.target.scrollHeight, 140)}px`;
  });

  $("chat-suggestions").querySelectorAll(".chip").forEach((chip) => {
    chip.addEventListener("click", () => sendChat({ text: chip.textContent.trim() }));
  });

  $("chat-photo").addEventListener("change", (e) => {
    const file = e.target.files?.[0];
    const bar = $("chat-attachment");
    if (!file) return;
    chat.photo = file;
    bar.innerHTML = `<span>📷 ${escapeHtml(file.name)}</span><button class="secondary-btn" type="button">Usuń</button>`;
    bar.querySelector("button").addEventListener("click", () => {
      chat.photo = null;
      bar.hidden = true;
      e.target.value = "";
    });
    bar.hidden = false;
    $("chat-input").focus();
  });

  $("chat-mic").addEventListener("click", async () => {
    const mic = $("chat-mic");
    if (chat.recorder) {
      chat.recorder.stop();
      return;
    }
    if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) {
      chatBubble("error", "Mikrofon działa tylko na tym komputerze (localhost) albo przez HTTPS. Napisz wiadomość.");
      return;
    }
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch (_) {
      chatBubble("error", "Brak dostępu do mikrofonu.");
      return;
    }
    const recorder = new MediaRecorder(stream);
    const chunks = [];
    recorder.ondataavailable = (e) => e.data.size && chunks.push(e.data);
    recorder.onstop = () => {
      stream.getTracks().forEach((track) => track.stop());
      chat.recorder = null;
      mic.setAttribute("aria-pressed", "false");
      const audio = new Blob(chunks, { type: recorder.mimeType || "audio/webm" });
      const text = $("chat-input").value.trim();
      $("chat-input").value = "";
      if (audio.size) sendChat({ text, audio });
    };
    chat.recorder = recorder;
    recorder.start();
    mic.setAttribute("aria-pressed", "true");
  });

  // Demo replay: feeds curated demo_reports.json through the engine one by one, so the map fills up live.
  function describeReplayOutcome(data) {
    if (data.skipped) return { cls: "", text: data.reason };
    const result = data.result || {};
    if (data.error || result.error) return { cls: "danger", text: `Błąd: ${data.error || result.error}` };
    if (result.permission_required) return { cls: "warning", text: "Główna arteria, jedno zgłoszenie: czeka na zgodę dyspozytora" };
    if (result.saved) return { cls: "ok", text: `${result.citation || "Zapisano"}${result.outcome ? `, ${result.outcome}` : ""}` };
    return { cls: "danger", text: result.reason || "Nie zapisano" };
  }

  $("demo-replay").addEventListener("click", async () => {
    const btn = $("demo-replay");
    const feed = $("demo-feed");
    btn.disabled = true;
    feed.innerHTML = "";
    try {
      const listResp = await fetch("/api/demo/reports");
      const list = await listResp.json();
      if (!listResp.ok) throw new Error(list.error || "Brak pliku demo_reports.json");
      for (const report of list.reports || []) {
        const row = document.createElement("div");
        row.className = "item";
        row.innerHTML = `<span>${escapeHtml(report.raw_text)}</span><span class="item-sub">Sprawdzanie…</span>`;
        feed.prepend(row);
        const resp = await fetch("/api/demo/replay", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ id: report.id }),
        });
        const outcome = describeReplayOutcome(await resp.json());
        if (outcome.cls) row.classList.add(outcome.cls);
        row.lastElementChild.textContent = outcome.text;
        await refreshState();
        await new Promise((resolve) => setTimeout(resolve, 2000));
      }
    } catch (err) {
      feed.insertAdjacentHTML("afterbegin", `<p class="inline-error">${escapeHtml(err.message || err)}</p>`);
    } finally {
      btn.disabled = false;
    }
  });

  // System health: local DB, engine binary and the local Ollama model (no external hosts are contacted).
  async function refreshHealth() {
    const list = $("health-list");
    try {
      const health = await (await fetch("/api/health")).json();
      const ai = health.ollama || {};
      const aiText = ai.model_ok ? `${ai.model} gotowy` : ai.reachable ? `brak modelu ${ai.model}` : "wyłączony";
      list.innerHTML = `
        <div class="health-item ${health.engine_available ? "" : "bad"}"><b>${health.engine_available ? "Działa" : "Niedostępny"}</b>Silnik tras</div>
        <div class="health-item ${ai.model_ok ? "" : "bad"}"><b>${escapeHtml(aiText)}</b>Asystent AI (lokalny)</div>
        <div class="health-item ${health.db_ok ? "" : "bad"}"><b>${health.db_ok ? "Działa" : "Błąd"}</b>Baza danych</div>
        <div class="health-item"><b>${(state.dashboard?.poi_count ?? 0).toLocaleString("pl-PL")}</b>Miejsc na mapie</div>`;
    } catch (_) {
      list.innerHTML = `<div class="health-item bad"><b>Brak połączenia</b>Serwer mapy</div>`;
    }
  }
  refreshHealth();
  setInterval(refreshHealth, 15000);

  // Theme
  const THEME_ICONS = {
    light: '<path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5Z" />',
    dark: '<circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />',
  };
  function applyTheme(theme) {
    document.documentElement.setAttribute("data-theme", theme);
    const btn = $("theme-toggle");
    btn.querySelector("svg").innerHTML = THEME_ICONS[theme];
    btn.setAttribute("aria-label", theme === "light" ? "Tryb ciemny" : "Tryb jasny");
    requestRender();
  }
  applyTheme(localStorage.getItem("nk-theme") === "dark" ? "dark" : "light");
  $("theme-toggle").addEventListener("click", () => {
    const next = document.documentElement.getAttribute("data-theme") === "dark" ? "light" : "dark";
    localStorage.setItem("nk-theme", next);
    applyTheme(next);
  });

  // Map layers
  const layersPopover = $("layers-popover");
  $("layers-btn").addEventListener("click", (e) => {
    e.stopPropagation();
    const open = layersPopover.classList.toggle("open");
    $("layers-btn").setAttribute("aria-expanded", String(open));
  });
  document.addEventListener("click", (e) => {
    if (!layersPopover.contains(e.target)) {
      layersPopover.classList.remove("open");
      $("layers-btn").setAttribute("aria-expanded", "false");
    }
  });
  for (const key of Object.keys(state.layers)) {
    $(`layer-${key}`).addEventListener("change", (e) => {
      state.layers[key] = e.target.checked;
      if (key === "planb" && state.activeRoutePayload) renderRouteCard(state.activeRoutePayload);
      if (key === "ambulance") {
        renderAmbulanceLegend();
        refreshCoverage();
      }
      requestRender();
    });
  }

  // Locate & zoom
  $("locate-btn").addEventListener("click", () => {
    const coords = state.dashboard?.latest_route?.coords;
    if (coords?.length) fitCoords(coords);
    else flyTo(WARSAW_CENTER.lat, WARSAW_CENTER.lon, 0.42);
  });
  $("zoom-in-btn").addEventListener("click", () => {
    flyTo(state.camera.centerLat, state.camera.centerLon, state.camera.pixelsPerMeter * 1.6, 320);
  });
  $("zoom-out-btn").addEventListener("click", () => {
    flyTo(state.camera.centerLat, state.camera.centerLon, state.camera.pixelsPerMeter / 1.6, 320);
  });

  // Phone bottom sheet
  $("sheet-handle").addEventListener("click", () => {
    const expanded = $("panel").classList.toggle("expanded");
    $("sheet-handle").setAttribute("aria-expanded", String(expanded));
  });

  window.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      selectTab("route");
      $("route-to").focus();
      $("route-to").select();
    } else if (e.key === "Escape") {
      layersPopover.classList.remove("open");
      $("layers-btn").setAttribute("aria-expanded", "false");
    }
  });

  // Canvas pan & wheel zoom (zooms toward the cursor, like every map app)
  canvas.addEventListener("pointerdown", (e) => {
    state.cameraFlight = null;
    state.dragging = true;
    canvas.classList.add("dragging");
    state.dragStart = { x: e.clientX, y: e.clientY, lat: state.camera.centerLat, lon: state.camera.centerLon };
  });
  window.addEventListener("pointermove", (e) => {
    if (!state.dragging) return;
    const dx = e.clientX - state.dragStart.x;
    const dy = e.clientY - state.dragStart.y;
    state.camera.centerLon = state.dragStart.lon - dx / (state.camera.pixelsPerMeter * METERS_PER_DEG_LON);
    state.camera.centerLat = state.dragStart.lat + dy / (state.camera.pixelsPerMeter * METERS_PER_DEG_LAT);
    requestRender();
  });
  window.addEventListener("pointerup", () => {
    state.dragging = false;
    canvas.classList.remove("dragging");
  });
  canvas.addEventListener(
    "wheel",
    (e) => {
      e.preventDefault();
      state.cameraFlight = null;
      const before = unproject(e.clientX, e.clientY);
      const factor = Math.exp(-e.deltaY * 0.0015);
      state.camera.pixelsPerMeter = Math.min(Math.max(state.camera.pixelsPerMeter * factor, 0.08), 3.0);
      const after = unproject(e.clientX, e.clientY);
      state.camera.centerLat += before.lat - after.lat;
      state.camera.centerLon += before.lon - after.lon;
      requestRender();
    },
    { passive: false }
  );

  window.addEventListener("resize", () => {
    resizeCanvas();
    placeTabThumb();
  });
  resizeCanvas();
  placeTabThumb();
  document.fonts?.ready.then(placeTabThumb);
  initData();
})();
