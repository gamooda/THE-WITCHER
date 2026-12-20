const invoke = window.__TAURI__.core.invoke;
const listen = window.__TAURI__.event.listen;

const el = id => document.getElementById(id);
const state = {
  processes: [],
  selectedPid: null,
  recording: false,
  samples: [],
  sampleCount: 0,
  stutters: 0,
  optimizationActive: false,
  optimizationBusy: false,
  optimizationMarker: null,
  optimizationMarkerTime: null,
  beforeSummary: null,
  afterSummary: null,
  completedFrameMetrics: null,
  completedBeforeFrameMetrics: null,
  completedAfterFrameMetrics: null,
  hover: null,
  lastReport: ""
};

const format = (value, digits = 1) => value === null || value === undefined || !Number.isFinite(Number(value)) ? "—" : Number(value).toFixed(digits);
const mb = value => value === null || value === undefined ? "—" : format(value, 0) + " МБ";
const avg = (values, getter) => {
  const valid = values.map(getter).filter(value => value !== null && value !== undefined && Number.isFinite(Number(value))).map(Number);
  return valid.length ? valid.reduce((sum, value) => sum + value, 0) / valid.length : null;
};

function setStatus(text, mode = "") {
  el("statusText").textContent = text;
  el("statusDot").className = "status-dot " + mode;
}

function setRecording(recording) {
  state.recording = recording;
  el("startButton").disabled = recording || !state.selectedPid;
  el("stopButton").disabled = !recording;
  el("refreshButton").disabled = recording;
  el("processSelect").disabled = recording;
  el("optimizeButton").disabled = !state.selectedPid || state.optimizationActive || state.optimizationBusy;
  el("rollbackButton").disabled = recording || !state.selectedPid || !state.optimizationActive;
  el("optimizationStatus").classList.toggle("active", state.optimizationActive);
  setStatus(recording ? "Идёт запись" : state.selectedPid ? "Процесс выбран" : "Ожидание процесса", recording ? "recording" : state.selectedPid ? "online" : "");
}

function updateProcessOptions() {
  const select = el("processSelect");
  const previous = state.selectedPid;
  select.innerHTML = "";
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = "Выберите процесс...";
  select.appendChild(placeholder);
  for (const process of state.processes) {
    const option = document.createElement("option");
    option.value = String(process.pid);
    option.textContent = (process.isWitcher ? "◆ " : "") + process.name + " [PID " + process.pid + "]";
    select.appendChild(option);
  }
  const witcher = state.processes.find(process => process.isWitcher);
  const preferred = state.processes.find(process => process.pid === previous) || witcher;
  if (preferred) {
    select.value = String(preferred.pid);
    state.selectedPid = preferred.pid;
    el("selectedPath").textContent = preferred.exePath || "Путь к исполняемому файлу недоступен";
    el("startButton").disabled = false;
  } else {
    state.selectedPid = null;
    el("selectedPath").textContent = "Процесс witcher.exe не найден. Запустите игру или выберите другой процесс.";
  }
  setRecording(state.recording);
}

async function refreshProcesses() {
  try {
    state.processes = await invoke("get_processes");
    updateProcessOptions();
    if (state.selectedPid) await inspectTarget();
    else setStatus("Процесс не найден");
  } catch (error) {
    setStatus("Ошибка: " + error);
  }
}

function fileName(path) {
  return String(path).split(/[\\/]/).filter(Boolean).pop() || path;
}

function renderStaticInfo(info) {
  el("selectedPath").textContent = info.exePath;
  const paths = info.nonSystemDllPaths || [];
  el("dllSummary").textContent = paths.length + " сторонних DLL · " + (info.detectedHooks || []).length + " хуков";
  el("dllList").innerHTML = "";
  for (const path of paths.slice(0, 8)) {
    const tag = document.createElement("span");
    tag.className = "tag " + ((info.detectedHooks || []).some(hook => hook.toLowerCase().includes(fileName(path).toLowerCase())) ? "hook" : "");
    tag.textContent = fileName(path);
    tag.title = path;
    el("dllList").appendChild(tag);
  }
  if (paths.length > 8) {
    const more = document.createElement("span");
    more.className = "tag";
    more.textContent = "+" + (paths.length - 8) + " DLL";
    el("dllList").appendChild(more);
  }
  if (!paths.length) {
    const empty = document.createElement("span");
    empty.className = "detail-empty";
    empty.textContent = "Несистемные DLL не обнаружены";
    el("dllList").appendChild(empty);
  }
  if (info.detectedHooks?.length) {
    for (const hook of info.detectedHooks.slice(0, 3)) {
      const tag = document.createElement("span");
      tag.className = "tag hook";
      tag.textContent = hook;
      tag.title = hook;
      el("dllList").appendChild(tag);
    }
  }
  const overrideFiles = (info.overrideFiles || []).filter(path => !path.startsWith("System\\") && !path.startsWith("System/"));
  el("overrideSummary").textContent = overrideFiles.length ? overrideFiles.length + " файлов" : "Файлы не найдены";
  el("overridePath").textContent = info.overridePath || "";
}

async function inspectTarget() {
  if (!state.selectedPid) return;
  try {
    const info = await invoke("inspect_target", { pid: state.selectedPid });
    renderStaticInfo(info);
    setStatus(state.recording ? "Идёт запись" : "Процесс проверен", state.recording ? "recording" : "online");
    await refreshOptimizationState();
  } catch (error) {
    el("selectedPath").textContent = String(error);
    setStatus("Не удалось прочитать процесс");
  }
}

function summarizeSamples(samples, stutterBase = 0) {
  const frames = samples.map(sample => sample.frametimeMs).filter(value => value !== null && value !== undefined && Number.isFinite(Number(value))).map(Number);
  let low1Fps = avg(samples, sample => sample.low1Fps);
  if (low1Fps === null && frames.length) {
    frames.sort((a, b) => b - a);
    const count = Math.max(1, Math.ceil(frames.length * .01));
    const average = frames.slice(0, count).reduce((sum, value) => sum + value, 0) / count;
    if (average > 0) low1Fps = 1000 / average;
  }
  const last = samples[samples.length - 1];
  return {
    fps: avg(samples, sample => sample.fps),
    low1Fps,
    frametimeMs: avg(samples, sample => sample.frametimeMs),
    topThreadCpuPercent: avg(samples, sample => sample.topThreadCpuPercent),
    maxCorePercent: avg(samples, sample => sample.maxCorePercent),
    gpuPercent: avg(samples, sample => sample.gpuPercent),
    diskMbS: avg(samples, sample => (sample.diskReadMbS || 0) + (sample.diskWriteMbS || 0)),
    stutters: last ? Math.max(0, (last.stutterCount || 0) - stutterBase) : 0
  };
}

function deltaText(before, after, digits = 1, suffix = "") {
  if (before === null || before === undefined || after === null || after === undefined) return "—";
  const delta = Number(after) - Number(before);
  const percent = Math.abs(Number(before)) > 0.000001 ? format(delta / Math.abs(Number(before)) * 100, 1) + "%" : "н/д";
  return (delta > 0 ? "+" : "") + format(delta, digits) + suffix + " (" + percent + ")";
}

function receiveOptimizationMarker(payload) {
  const index = typeof payload === "object" && payload !== null ? payload.sampleIndex : payload;
  state.optimizationMarker = Number(index);
  state.optimizationMarkerTime = typeof payload === "object" && payload !== null ? payload.timestamp || null : null;
  state.beforeSummary = null;
  finalizeOptimizationMarker();
  renderCompare();
  drawCharts();
}

function finalizeOptimizationMarker() {
  if (state.optimizationMarker === null || state.samples.length < state.optimizationMarker || state.beforeSummary) return;
  const split = Math.max(0, Math.min(state.samples.length, state.optimizationMarker));
  state.beforeSummary = summarizeSamples(state.samples.slice(0, split));
}

function renderCompare() {
  const body = el("compareBody");
  if (state.optimizationMarker === null) {
    el("compareState").textContent = "Нажмите «Оптимизировать» во время активной записи, чтобы сравнить показатели до и после";
    el("compareMarker").textContent = "MARKER: —";
    body.innerHTML = "<tr><td>FPS / 1% Low</td><td>—</td><td>—</td><td>—</td></tr><tr><td>Frametime</td><td>—</td><td>—</td><td>—</td></tr><tr><td>Main thread / Peak core</td><td>—</td><td>—</td><td>—</td></tr><tr><td>GPU / Disk</td><td>—</td><td>—</td><td>—</td></tr><tr><td>Статтеры</td><td>—</td><td>—</td><td>—</td></tr>";
    return;
  }
  const markerTime = state.optimizationMarkerTime || "";
  el("compareMarker").textContent = "MARKER: " + state.optimizationMarker + (markerTime ? " · " + markerTime : "");
  if (!state.beforeSummary) {
    el("compareState").textContent = "Маркер установлен, ожидается синхронизация телеметрии.";
    return;
  }
  const split = Math.max(0, Math.min(state.samples.length, state.optimizationMarker));
  const before = state.beforeSummary;
  const afterSamples = state.samples.slice(split);
  const after = summarizeSamples(afterSamples, before.stutters);
  const applyFrameMetrics = (summary, metrics) => {
    if (!metrics) return;
    summary.fps = metrics.averageFps;
    summary.low1Fps = metrics.low1Fps;
    summary.frametimeMs = metrics.averageFrametimeMs;
  };
  applyFrameMetrics(before, state.completedBeforeFrameMetrics);
  applyFrameMetrics(after, state.completedAfterFrameMetrics);
  state.afterSummary = after;
  const cell = value => value === null || value === undefined ? "—" : format(value, 1);
  const pair = (beforeValue, afterValue, label, suffix = "") => label + " " + deltaText(beforeValue, afterValue, 1, suffix);
  const rows = [
    ["FPS / 1% Low", cell(before.fps) + " / " + cell(before.low1Fps), cell(after.fps) + " / " + cell(after.low1Fps), pair(before.fps, after.fps, "FPS") + " · " + pair(before.low1Fps, after.low1Fps, "Low")],
    ["Frametime avg", cell(before.frametimeMs) + " мс", cell(after.frametimeMs) + " мс", deltaText(before.frametimeMs, after.frametimeMs, 2, " мс")],
    ["Main thread / Peak core", cell(before.topThreadCpuPercent) + "% / " + cell(before.maxCorePercent) + "%", cell(after.topThreadCpuPercent) + "% / " + cell(after.maxCorePercent) + "%", pair(before.topThreadCpuPercent, after.topThreadCpuPercent, "Thread", " п.п.") + " · " + pair(before.maxCorePercent, after.maxCorePercent, "Core", " п.п.")],
    ["GPU / Disk R+W", cell(before.gpuPercent) + "% / " + cell(before.diskMbS) + " МБ/с", cell(after.gpuPercent) + "% / " + cell(after.diskMbS) + " МБ/с", pair(before.gpuPercent, after.gpuPercent, "GPU", " п.п.") + " · " + deltaText(before.diskMbS, after.diskMbS, 2, " МБ/с")],
    ["Статтеры", String(before.stutters), afterSamples.length ? String(after.stutters) : "—", afterSamples.length ? deltaText(before.stutters, after.stutters, 0) : "—"]
  ];
  body.innerHTML = rows.map(row => "<tr><td>" + row[0] + "</td><td>" + row[1] + "</td><td>" + row[2] + "</td><td>" + row[3] + "</td></tr>").join("");
  const afterHasFrameData = Boolean(state.completedAfterFrameMetrics?.frameCount);
  if (!afterSamples.length && !state.recording && !afterHasFrameData) {
    el("compareState").textContent = "Маркер установлен после завершения записи. Данных ПОСЛЕ нет — для сравнения начните запись до оптимизации.";
  } else if (!beforeSummaryHasData(before)) {
    el("compareState").textContent = "Маркер установлен, но данных ДО недостаточно. Продолжайте запись для фазы ПОСЛЕ.";
  } else if (!afterSamples.length && !afterHasFrameData) {
    el("compareState").textContent = "Маркер установлен. Ожидание первых сэмплов ПОСЛЕ оптимизации.";
  } else {
    el("compareState").textContent = "ДО: " + split + " сэмплов · ПОСЛЕ: " + afterSamples.length + " · FPS/Frametime рассчитаны по кадрам PresentMon";
  }
}

function beforeSummaryHasData(summary) {
  return summary.fps !== null || summary.frametimeMs !== null;
}

function applyFinalFrameMetrics(result) {
  const metrics = result?.frameMetrics;
  if (!metrics) return;
  state.completedFrameMetrics = metrics;
  state.completedBeforeFrameMetrics = result.beforeFrameMetrics || null;
  state.completedAfterFrameMetrics = result.afterFrameMetrics || null;
  if (metrics.frameCount > 0) {
    el("fpsValue").textContent = format(metrics.currentFps, 1);
    el("avgFpsValue").textContent = format(metrics.averageFps, 1);
    el("lowFpsValue").textContent = format(metrics.low1Fps, 1);
    el("frameValue").textContent = format(metrics.currentFrametimeMs, 2);
    el("fpsChartRange").textContent = metrics.frameCount + " кадров PresentMon";
  }
  finalizeOptimizationMarker();
  renderCompare();
  drawCharts();
}

function updateMetrics(m) {
  el("fpsValue").textContent = format(m.fps, 1);
  el("avgFpsValue").textContent = format(m.averageFps, 1);
  el("lowFpsValue").textContent = format(m.low1Fps, 1);
  el("frameValue").textContent = format(m.frametimeMs, 2);
  el("coreValue").textContent = format(m.maxCorePercent, 1);
  el("threadValue").textContent = format(m.topThreadCpuPercent, 1);
  el("threadIdValue").textContent = m.topThreadId ?? "—";
  el("cpuTotalValue").textContent = format(m.cpuTotalPercent, 1) + "%";
  el("gpuValue").textContent = format(m.gpuPercent, 1);
  el("gpuClockValue").textContent = m.gpuClockMhz === null ? "—" : format(m.gpuClockMhz, 0) + " МГц";
  el("ramValue").textContent = format(m.workingSetMb, 0);
  el("privateValue").textContent = mb(m.privateBytesMb);
  el("vramValue").textContent = format(m.gpuVramMb, 0);
  el("processVramValue").textContent = mb(m.processGpuVramMb);
  el("diskReadValue").textContent = format(m.diskReadMbS, 1);
  el("diskWriteValue").textContent = format(m.diskWriteMbS, 1);
  el("pageFaultValue").textContent = "PF/s " + format(m.pageFaultsSec, 0);
  el("stutterValue").textContent = m.stutterCount;
  el("sampleValue").textContent = state.sampleCount;
  if (m.telemetryNote) el("captureNote").textContent = m.telemetryNote;
  state.stutters = m.stutterCount;
  state.samples.push(m);
  state.sampleCount = state.samples.length;
  if (state.optimizationMarker !== null && !state.beforeSummary) finalizeOptimizationMarker();
  renderCompare();
  renderLiveVerdict(m);
  drawCharts();
}

function renderLiveVerdict(m) {
  let verdict = "Собираются данные. Для вывода о лимите нужны стабильная игровая сцена и несколько минут записи.";
  if (m.topThreadCpuPercent >= 90 && (m.gpuPercent === null || m.gpuPercent < 85)) {
    verdict = "Вероятное ограничение главным потоком игры: поток близок к полной загрузке одного ядра, а GPU имеет запас.";
  } else if (m.gpuPercent !== null && m.gpuPercent >= 95) {
    verdict = "Вероятное ограничение GPU: видеокарта работает почти на полной загрузке.";
  } else if (m.frametimeMs !== null && m.frametimeMs > 30) {
    verdict = "Обнаружена высокая задержка кадра. Сопоставьте CPU, GPU, диск и PF/s на графиках.";
  } else if (m.maxCorePercent >= 95) {
    verdict = "Одно из логических ядер системы перегружено. Проверьте главный поток игры и фоновые процессы.";
  }
  if (state.optimizationMarker !== null) verdict += " Сравнение ДО/ПОСЛЕ оптимизации активно.";
  const presentMode = m.presentMode || "н/д";
  const displayInterval = m.displayIntervalMs;
  verdict += "\nPresentMode: " + presentMode + " · MsBetweenDisplayChange: " + format(displayInterval, 2) + " мс.";
  if (String(presentMode).toLowerCase().includes("composed: copy") && Number.isFinite(Number(displayInterval)) && Number(displayInterval) >= 30 && Number(displayInterval) <= 36.7) {
    verdict += "\nПРЕДУПРЕЖДЕНИЕ: игра выводится в оконном режиме через композитор DWM; интервал около 33,3 мс указывает на жёсткое ограничение около 30 FPS.";
  }
  el("analysisText").textContent = verdict;
}

function traceSmooth(ctx, points) {
  if (!points.length) return;
  ctx.moveTo(points[0].x, points[0].y);
  for (let i = 0; i < points.length - 1; i++) {
    const p0 = points[Math.max(0, i - 1)];
    const p1 = points[i];
    const p2 = points[i + 1];
    const p3 = points[Math.min(points.length - 1, i + 2)];
    const cp1x = p1.x + (p2.x - p0.x) / 6;
    const cp1y = p1.y + (p2.y - p0.y) / 6;
    const cp2x = p2.x - (p3.x - p1.x) / 6;
    const cp2y = p2.y - (p3.y - p1.y) / 6;
    ctx.bezierCurveTo(cp1x, cp1y, cp2x, cp2y, p2.x, p2.y);
  }
}

function chartSampleX(sample, index, samples, pad, innerW) {
  const first = Number(samples[0]?.elapsedMs);
  const last = Number(samples[samples.length - 1]?.elapsedMs);
  const current = Number(sample?.elapsedMs);
  if (Number.isFinite(first) && Number.isFinite(last) && Number.isFinite(current) && last > first) {
    return pad + innerW * Math.max(0, Math.min(1, (current - first) / (last - first)));
  }
  return pad + innerW * (index / Math.max(1, samples.length - 1));
}

function drawLine(ctx, samples, key, maxValue, color, pad, innerW, innerH) {
  const segments = [];
  let points = [];
  let ema = null;
  const alpha = 0.38;
  samples.forEach((sample, index) => {
    const raw = sample[key];
    if (raw === null || raw === undefined || !Number.isFinite(Number(raw))) {
      if (points.length) segments.push(points);
      points = [];
      ema = null;
      return;
    }
    const value = Number(raw);
    ema = ema === null ? value : alpha * value + (1 - alpha) * ema;
    const x = chartSampleX(sample, index, samples, pad, innerW);
    const y = pad + innerH * (1 - Math.max(0, Math.min(ema / maxValue, 1)));
    points.push({ x, y });
  });
  if (points.length) segments.push(points);
  if (!segments.length) return;
  const gradient = ctx.createLinearGradient(0, pad, 0, pad + innerH);
  gradient.addColorStop(0, color + "35");
  gradient.addColorStop(1, color + "00");
  for (const segment of segments) {
    if (!segment.length) continue;
    if (segment.length > 1) {
      ctx.beginPath();
      traceSmooth(ctx, segment);
      ctx.lineTo(segment[segment.length - 1].x, pad + innerH);
      ctx.lineTo(segment[0].x, pad + innerH);
      ctx.closePath();
      ctx.fillStyle = gradient;
      ctx.fill();
    }
    ctx.beginPath();
    if (segment.length === 1) {
      ctx.arc(segment[0].x, segment[0].y, 1.6, 0, Math.PI * 2);
    } else {
      traceSmooth(ctx, segment);
    }
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.8;
    ctx.lineJoin = "round";
    ctx.lineCap = "round";
    ctx.stroke();
  }
}

function drawMarker(ctx, marker, count, pad, innerW, innerH) {
  if (marker === null || marker === undefined || marker < 0 || !count) return;
  const x = marker >= count ? pad + innerW : pad + innerW * marker / Math.max(1, count - 1);
  ctx.fillStyle = "rgba(91, 171, 126, .07)";
  ctx.fillRect(x, pad, pad + innerW - x, innerH);
  ctx.beginPath();
  ctx.setLineDash([4, 3]);
  ctx.strokeStyle = "#dcaa69";
  ctx.lineWidth = 1.5;
  ctx.moveTo(x, pad);
  ctx.lineTo(x, pad + innerH);
  ctx.stroke();
  ctx.setLineDash([]);
  ctx.font = "8px Segoe UI";
  ctx.fillStyle = "#e7bd7f";
  ctx.fillText("MARKER", Math.max(pad + 3, Math.min(x + 4, pad + innerW - 48)), pad + 10);
}

function drawTooltip(ctx, chartId, sample, index, width, height, pad, innerW, innerH) {
  if (!sample) return;
  const x = chartSampleX(sample, index, state.samples, pad, innerW);
  ctx.beginPath();
  ctx.strokeStyle = "rgba(225,235,247,.35)";
  ctx.lineWidth = 1;
  ctx.moveTo(x, pad);
  ctx.lineTo(x, pad + innerH);
  ctx.stroke();
  const lines = chartId === "fpsChart"
    ? [
        "#" + (index + 1) + " · " + (sample.timestamp || ""),
        "FPS " + format(sample.fps, 2) + " · Frametime " + format(sample.frametimeMs, 3) + " ms",
        "AVG " + format(sample.averageFps, 2) + " · 1% Low " + format(sample.low1Fps, 2)
      ]
    : [
        "#" + (index + 1) + " · " + (sample.timestamp || ""),
        "Main thread " + format(sample.topThreadCpuPercent, 2) + "% · TID " + (sample.topThreadId ?? "—"),
        "Peak core " + format(sample.maxCorePercent, 2) + "% · Total CPU " + format(sample.cpuTotalPercent, 2) + "%",
        "GPU " + format(sample.gpuPercent, 2) + "% · Disk R/W " + format(sample.diskReadMbS, 2) + " / " + format(sample.diskWriteMbS, 2) + " MB/s"
      ];
  ctx.font = "8px Segoe UI";
  const boxWidth = Math.min(width - 16, Math.max(176, ...lines.map(line => ctx.measureText(line).width + 16)));
  const boxHeight = lines.length * 12 + 10;
  const boxX = Math.max(4, Math.min(width - boxWidth - 4, x + 10));
  const boxY = pad + 4;
  ctx.fillStyle = "rgba(8,13,20,.94)";
  ctx.strokeStyle = "rgba(139,160,184,.48)";
  ctx.lineWidth = 1;
  ctx.fillRect(boxX, boxY, boxWidth, boxHeight);
  ctx.strokeRect(boxX, boxY, boxWidth, boxHeight);
  ctx.fillStyle = "#dce6f2";
  lines.forEach((line, lineIndex) => ctx.fillText(line, boxX + 8, boxY + 13 + lineIndex * 12));
}

function chartSampleSet() {
  const total = state.samples.length;
  const step = Math.max(1, Math.ceil(total / 600));
  const samples = [];
  for (let index = 0; index < total; index += step) samples.push(state.samples[index]);
  if (total && samples[samples.length - 1] !== state.samples[total - 1]) samples.push(state.samples[total - 1]);
  return { samples, step };
}

function drawOneChart(id, samples, keys, maxValues, colors, totalCount) {
  const canvas = el(id);
  const ctx = canvas.getContext("2d");
  const dpr = window.devicePixelRatio || 1;
  const width = Math.max(1, canvas.clientWidth);
  const height = Math.max(1, canvas.clientHeight);
  if (canvas.width !== Math.round(width * dpr) || canvas.height !== Math.round(height * dpr)) {
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
  }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);
  const pad = 7;
  const innerW = width - pad * 2;
  const innerH = height - pad * 2;
  ctx.strokeStyle = "rgba(130,148,169,.14)";
  ctx.lineWidth = 1;
  for (let i = 0; i <= 4; i++) {
    const y = pad + innerH * i / 4;
    ctx.beginPath();
    ctx.moveTo(pad, y);
    ctx.lineTo(width - pad, y);
    ctx.stroke();
  }
  for (let i = 0; i <= 6; i++) {
    const x = pad + innerW * i / 6;
    ctx.beginPath();
    ctx.moveTo(x, pad);
    ctx.lineTo(x, pad + innerH);
    ctx.stroke();
  }
  drawMarker(ctx, state.optimizationMarker, totalCount, pad, innerW, innerH);
  for (let i = 0; i < keys.length; i++) drawLine(ctx, samples, keys[i], maxValues[i], colors[i], pad, innerW, innerH);
  if (state.hover?.chartId === id && state.samples.length) {
    const index = Math.max(0, Math.min(state.samples.length - 1, state.hover.index));
    drawTooltip(ctx, id, state.samples[index], index, width, height, pad, innerW, innerH);
  }
}

function drawCharts() {
  if (!el("fpsChart") || !el("cpuChart")) return;
  const chart = chartSampleSet();
  const fpsValues = chart.samples.map(sample => sample.fps).filter(value => Number.isFinite(value));
  const maxFps = Math.max(60, ...fpsValues, 60);
  const frameValues = chart.samples.map(sample => sample.frametimeMs).filter(value => Number.isFinite(value));
  const maxFrame = Math.max(30, ...frameValues, 30);
  drawOneChart("fpsChart", chart.samples, ["fps", "frametimeMs"], [maxFps, maxFrame], ["#d3aa69", "#70a9d8"], state.samples.length);
  drawOneChart("cpuChart", chart.samples, ["topThreadCpuPercent", "maxCorePercent", "cpuTotalPercent"], [100, 100, 100], ["#70cba1", "#d67e76", "#ae9be8"], state.samples.length);
  const minutes = state.sampleCount / 600;
  el("fpsChartRange").textContent = state.samples.length ? state.samples.length + " точек · " + format(minutes, 1) + " мин" : "Ожидание данных";
}

async function refreshOptimizationState() {
  if (!state.selectedPid) return;
  try {
    const result = await invoke("get_optimization_state", { pid: state.selectedPid });
    state.optimizationActive = Boolean(result.active);
    el("optimizationStatus").textContent = result.message;
    setRecording(state.recording);
  } catch (error) {
    state.optimizationActive = false;
    el("optimizationStatus").textContent = String(error);
    setRecording(state.recording);
  }
}

async function optimizeSelected() {
  if (!state.selectedPid || state.optimizationBusy || state.optimizationActive) return;
  state.optimizationBusy = true;
  el("optimizeButton").disabled = true;
  el("optimizationStatus").textContent = "Применение настроек...";
  try {
    const sampleIndex = !state.recording && state.samples.length ? state.samples.length : null;
    const result = await invoke("optimize_process", { pid: state.selectedPid, sampleIndex });
    state.optimizationActive = true;
    el("optimizationStatus").textContent = result.message + " · Ядра: " + result.allowedCores + " · " + result.enginefixStatus;
    el("optimizationStatus").classList.add("active");
    if (state.recording) {
      el("compareState").textContent = "Оптимизация применена, фиксируется граница фаз...";
    }
    await inspectTarget();
  } catch (error) {
    el("optimizationStatus").textContent = String(error);
  }
  state.optimizationBusy = false;
  setRecording(state.recording);
}

async function rollbackSelected() {
  if (!state.selectedPid) return;
  el("rollbackButton").disabled = true;
  try {
    const message = await invoke("rollback_process_optimization", { pid: state.selectedPid });
    state.optimizationActive = false;
    el("optimizationStatus").textContent = message;
    el("optimizationStatus").classList.remove("active");
    await inspectTarget();
  } catch (error) {
    el("optimizationStatus").textContent = String(error);
  }
  setRecording(state.recording);
}

async function startRecording() {
  if (!state.selectedPid) return;
  state.samples = [];
  state.sampleCount = 0;
  state.stutters = 0;
  state.optimizationMarker = null;
  state.optimizationMarkerTime = null;
  state.beforeSummary = null;
  state.afterSummary = null;
  state.completedFrameMetrics = null;
  state.completedBeforeFrameMetrics = null;
  state.completedAfterFrameMetrics = null;
  state.hover = null;
  state.lastReport = "";
  el("copyReportButton").disabled = true;
  el("copyStatus").textContent = "";
  el("analysisState").textContent = "Запись активна";
  el("analysisText").textContent = "Собираются FPS, frametime, потоки CPU, GPU, память и дисковые счётчики.";
  renderCompare();
  drawCharts();
  try {
    const message = await invoke("start_recording", { pid: state.selectedPid });
    setRecording(true);
    el("reportPaths").textContent = "";
    el("analysisText").textContent = message;
  } catch (error) {
    el("analysisText").textContent = String(error);
    setRecording(false);
  }
}

async function stopRecording() {
  try {
    const result = await invoke("stop_recording");
    setRecording(false);
    el("analysisState").textContent = "Отчёт готов";
    el("analysisText").textContent = result.analysis;
    applyFinalFrameMetrics(result);
    state.lastReport = result.reportText || "";
    el("copyReportButton").disabled = !state.lastReport;
    el("reportPaths").innerHTML = "";
    const report = document.createElement("div");
    report.textContent = "TXT: " + result.reportPath;
    report.title = result.reportPath;
    const csv = document.createElement("div");
    csv.textContent = "CSV: " + result.metricsPath;
    csv.title = result.metricsPath;
    el("reportPaths").append(report, csv);
  } catch (error) {
    el("analysisText").textContent = String(error);
    setRecording(false);
  }
}

async function copyReport() {
  if (!state.lastReport) return;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(state.lastReport);
    } else {
      const textarea = document.createElement("textarea");
      textarea.value = state.lastReport;
      textarea.style.position = "fixed";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      const copied = document.execCommand("copy");
      textarea.remove();
      if (!copied) throw new Error("Не удалось скопировать отчёт");
    }
    el("copyStatus").textContent = "Отчёт скопирован";
  } catch (error) {
    el("copyStatus").textContent = "Ошибка копирования: " + error;
  }
}

el("refreshButton").addEventListener("click", refreshProcesses);
el("processSelect").addEventListener("change", async event => {
  const pid = Number(event.target.value);
  state.selectedPid = Number.isFinite(pid) && pid > 0 ? pid : null;
  const process = state.processes.find(entry => entry.pid === state.selectedPid);
  el("selectedPath").textContent = process?.exePath || "Выберите процесс";
  state.optimizationActive = false;
  setRecording(false);
  if (state.selectedPid) await inspectTarget();
  else setStatus("Ожидание процесса");
});
el("startButton").addEventListener("click", startRecording);
el("stopButton").addEventListener("click", stopRecording);
el("optimizeButton").addEventListener("click", optimizeSelected);
el("rollbackButton").addEventListener("click", rollbackSelected);
el("logsButton").addEventListener("click", () => invoke("open_logs_folder").catch(error => {
  el("analysisText").textContent = String(error);
}));
el("copyReportButton").addEventListener("click", copyReport);

listen("metrics", event => {
  state.sampleCount += 1;
  updateMetrics(event.payload);
});
listen("optimization_marker", event => {
  receiveOptimizationMarker(event.payload);
});
listen("recording_finished", event => {
  const result = event.payload;
  el("analysisState").textContent = "Отчёт готов";
  el("analysisText").textContent = result.analysis;
  applyFinalFrameMetrics(result);
  state.lastReport = result.reportText || state.lastReport;
  el("copyReportButton").disabled = !state.lastReport;
});
listen("recording_error", event => {
  el("analysisText").textContent = String(event.payload);
  setRecording(false);
});

refreshProcesses();
setInterval(() => {
  if (!state.recording) refreshProcesses();
}, 5000);

for (const chartId of ["fpsChart", "cpuChart"]) {
  const canvas = el(chartId);
  canvas.addEventListener("pointermove", event => {
    if (!state.samples.length) return;
    const rect = canvas.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (event.clientX - rect.left) / Math.max(1, rect.width)));
    state.hover = {
      chartId,
      index: Math.round(ratio * Math.max(0, state.samples.length - 1))
    };
    drawCharts();
  });
  canvas.addEventListener("pointerleave", () => {
    if (state.hover?.chartId === chartId) {
      state.hover = null;
      drawCharts();
    }
  });
}

window.addEventListener("resize", drawCharts);
