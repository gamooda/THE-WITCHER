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
  beforeSummary: null,
  afterSummary: null,
  afterAccumulator: null,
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

function makeAccumulator() {
  return {
    count: 0,
    sums: {
      fps: 0,
      low1Fps: 0,
      frametimeMs: 0,
      topThreadCpuPercent: 0,
      maxCorePercent: 0,
      gpuPercent: 0,
      diskMbS: 0
    },
    counts: {
      fps: 0,
      low1Fps: 0,
      frametimeMs: 0,
      topThreadCpuPercent: 0,
      maxCorePercent: 0,
      gpuPercent: 0,
      diskMbS: 0
    },
    stutters: 0
  };
}

function addMetric(accumulator, key, value) {
  if (value === null || value === undefined || !Number.isFinite(Number(value))) return;
  accumulator.sums[key] += Number(value);
  accumulator.counts[key] += 1;
}

function addAfterSample(sample) {
  const accumulator = state.afterAccumulator;
  if (!accumulator) return;
  accumulator.count += 1;
  addMetric(accumulator, "fps", sample.fps);
  addMetric(accumulator, "low1Fps", sample.low1Fps);
  addMetric(accumulator, "frametimeMs", sample.frametimeMs);
  addMetric(accumulator, "topThreadCpuPercent", sample.topThreadCpuPercent);
  addMetric(accumulator, "maxCorePercent", sample.maxCorePercent);
  addMetric(accumulator, "gpuPercent", sample.gpuPercent);
  const disk = (sample.diskReadMbS || 0) + (sample.diskWriteMbS || 0);
  addMetric(accumulator, "diskMbS", disk);
  const baseline = state.beforeSummary?.stutters || 0;
  accumulator.stutters = Math.max(0, (sample.stutterCount || 0) - baseline);
}

function accumulatorAverage(accumulator, key) {
  const count = accumulator?.counts[key] || 0;
  return count ? accumulator.sums[key] / count : null;
}

function summarizeSamples(samples) {
  const frames = samples.map(sample => sample.frametimeMs).filter(value => value !== null && value !== undefined && Number.isFinite(Number(value))).map(Number);
  let low1Fps = null;
  if (frames.length) {
    frames.sort((a, b) => b - a);
    const count = Math.max(1, Math.ceil(frames.length * .01));
    const average = frames.slice(0, count).reduce((sum, value) => sum + value, 0) / count;
    if (average > 0) low1Fps = 1000 / average;
  }
  return {
    fps: avg(samples, sample => sample.fps),
    low1Fps,
    frametimeMs: avg(samples, sample => sample.frametimeMs),
    topThreadCpuPercent: avg(samples, sample => sample.topThreadCpuPercent),
    maxCorePercent: avg(samples, sample => sample.maxCorePercent),
    gpuPercent: avg(samples, sample => sample.gpuPercent),
    diskMbS: avg(samples, sample => (sample.diskReadMbS || 0) + (sample.diskWriteMbS || 0)),
    stutters: samples.length ? samples[samples.length - 1].stutterCount || 0 : 0
  };
}

function receiveOptimizationMarker(index) {
  state.optimizationMarker = Number(index);
  finalizeOptimizationMarker();
  drawCharts();
}

function finalizeOptimizationMarker() {
  if (state.optimizationMarker === null || state.beforeSummary || state.sampleCount < state.optimizationMarker) return;
  const split = Math.max(0, Math.min(state.samples.length, state.optimizationMarker));
  state.beforeSummary = summarizeSamples(state.samples.slice(0, split));
  state.afterAccumulator = makeAccumulator();
  for (const sample of state.samples.slice(split)) addAfterSample(sample);
  renderCompare();
}

function renderCompare() {
  const body = el("compareBody");
  if (state.optimizationMarker === null || !state.beforeSummary) {
    el("compareState").textContent = "Сравнение появится после применения во время записи";
    el("compareMarker").textContent = "MARKER: —";
    body.innerHTML = "<tr><td>FPS / 1% Low</td><td>—</td><td>—</td></tr><tr><td>Frametime</td><td>—</td><td>—</td></tr><tr><td>Main thread / Peak core</td><td>—</td><td>—</td></tr><tr><td>GPU / Disk</td><td>—</td><td>—</td></tr><tr><td>Статтеры</td><td>—</td><td>—</td></tr>";
    return;
  }
  const before = state.beforeSummary;
  const acc = state.afterAccumulator || makeAccumulator();
  const after = {
    fps: accumulatorAverage(acc, "fps"),
    low1Fps: accumulatorAverage(acc, "low1Fps"),
    frametimeMs: accumulatorAverage(acc, "frametimeMs"),
    topThreadCpuPercent: accumulatorAverage(acc, "topThreadCpuPercent"),
    maxCorePercent: accumulatorAverage(acc, "maxCorePercent"),
    gpuPercent: accumulatorAverage(acc, "gpuPercent"),
    diskMbS: accumulatorAverage(acc, "diskMbS"),
    stutters: acc.stutters
  };
  const cell = value => value === null || value === undefined ? "—" : format(value, 1);
  body.innerHTML = [
    ["FPS / 1% Low", cell(before.fps) + " / " + cell(before.low1Fps), cell(after.fps) + " / " + cell(after.low1Fps)],
    ["Frametime avg", cell(before.frametimeMs) + " мс", cell(after.frametimeMs) + " мс"],
    ["Main thread / Peak core", cell(before.topThreadCpuPercent) + "% / " + cell(before.maxCorePercent) + "%", cell(after.topThreadCpuPercent) + "% / " + cell(after.maxCorePercent) + "%"],
    ["GPU / Disk R+W", cell(before.gpuPercent) + "% / " + cell(before.diskMbS) + " МБ/с", cell(after.gpuPercent) + "% / " + cell(after.diskMbS) + " МБ/с"],
    ["Статтеры", String(before.stutters), String(after.stutters)]
  ].map(row => "<tr><td>" + row[0] + "</td><td>" + row[1] + "</td><td>" + row[2] + "</td></tr>").join("");
  el("compareState").textContent = "Средние показатели обновляются в реальном времени";
  el("compareMarker").textContent = "MARKER: " + state.optimizationMarker;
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
  if (state.optimizationMarker !== null && !state.beforeSummary) {
    finalizeOptimizationMarker();
  } else if (state.optimizationMarker !== null && state.sampleCount > state.optimizationMarker) {
    addAfterSample(m);
  }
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
  el("analysisText").textContent = verdict;
}

function drawLine(ctx, samples, key, maxValue, color, pad, innerW, innerH, dpr) {
  ctx.beginPath();
  ctx.strokeStyle = color;
  ctx.lineWidth = 1.65;
  ctx.lineJoin = "round";
  let started = false;
  samples.forEach((sample, index) => {
    const raw = sample[key];
    if (raw === null || raw === undefined || !Number.isFinite(Number(raw))) {
      started = false;
      return;
    }
    const value = Number(raw);
    const x = pad + innerW * (index / Math.max(1, samples.length - 1));
    const y = pad + innerH * (1 - Math.max(0, Math.min(value / maxValue, 1)));
    if (!started) {
      ctx.moveTo(x, y);
      started = true;
    } else {
      ctx.lineTo(x, y);
    }
  });
  ctx.stroke();
}

function drawMarker(ctx, marker, count, pad, innerW, innerH) {
  if (marker === null || marker === undefined || marker < 0 || marker >= count) return;
  const x = pad + innerW * marker / Math.max(1, count - 1);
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
  ctx.fillText("ОПТИМИЗАЦИЯ", Math.min(x + 4, pad + innerW - 74), pad + 10);
}

function chartSampleSet() {
  const total = state.samples.length;
  const step = Math.max(1, Math.ceil(total / 600));
  const samples = [];
  for (let index = 0; index < total; index += step) samples.push(state.samples[index]);
  if (total && samples[samples.length - 1] !== state.samples[total - 1]) samples.push(state.samples[total - 1]);
  return { samples, step };
}

function drawOneChart(id, samples, step, keys, maxValues, colors) {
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
  ctx.strokeStyle = "rgba(130,148,169,.16)";
  ctx.lineWidth = 1;
  for (let i = 0; i <= 3; i++) {
    const y = pad + innerH * i / 3;
    ctx.beginPath();
    ctx.moveTo(pad, y);
    ctx.lineTo(width - pad, y);
    ctx.stroke();
  }
  for (let i = 0; i < keys.length; i++) drawLine(ctx, samples, keys[i], maxValues[i], colors[i], pad, innerW, innerH, dpr);
  const localMarker = state.optimizationMarker === null ? null : state.optimizationMarker / step;
  drawMarker(ctx, localMarker, samples.length, pad, innerW, innerH);
}

function drawCharts() {
  if (!el("fpsChart") || !el("cpuChart")) return;
  const chart = chartSampleSet();
  const fpsValues = chart.samples.map(sample => sample.fps).filter(value => Number.isFinite(value));
  const maxFps = Math.max(60, ...fpsValues, 60);
  const frameValues = chart.samples.map(sample => sample.frametimeMs).filter(value => Number.isFinite(value));
  const maxFrame = Math.max(30, ...frameValues, 30);
  drawOneChart("fpsChart", chart.samples, chart.step, ["fps", "frametimeMs"], [maxFps, maxFrame], ["#d3aa69", "#70a9d8"]);
  drawOneChart("cpuChart", chart.samples, chart.step, ["topThreadCpuPercent", "maxCorePercent", "cpuTotalPercent"], [100, 100, 100], ["#70cba1", "#d67e76", "#ae9be8"]);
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
    const result = await invoke("optimize_process", { pid: state.selectedPid });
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
  state.beforeSummary = null;
  state.afterAccumulator = null;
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
window.addEventListener("resize", drawCharts);
