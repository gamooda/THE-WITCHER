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
  optimizationActive: false
};

const format = (value, digits = 1) => value === null || value === undefined || !Number.isFinite(Number(value)) ? "—" : Number(value).toFixed(digits);
const mb = value => value === null || value === undefined ? "—" : format(value, 0) + " МБ";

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
  el("inspectButton").disabled = recording || !state.selectedPid;
  el("optimizeButton").disabled = recording || !state.selectedPid || state.optimizationActive;
  el("rollbackButton").disabled = recording || !state.selectedPid || !state.optimizationActive;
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
    option.textContent = (process.isWitcher ? "◆ " : "") + process.name + "  [PID " + process.pid + "]";
    if (process.isWitcher) option.dataset.witcher = "true";
    select.appendChild(option);
  }
  const witcher = state.processes.find(p => p.isWitcher);
  const preferred = state.processes.find(p => p.pid === previous) || witcher;
  if (preferred) {
    select.value = String(preferred.pid);
    state.selectedPid = preferred.pid;
    const target = state.processes.find(p => p.pid === preferred.pid);
    el("selectedPath").textContent = target?.exePath || "Путь к исполняемому файлу недоступен";
    el("inspectButton").disabled = false;
    el("startButton").disabled = false;
  } else {
    state.selectedPid = null;
    el("selectedPath").textContent = "Процесс witcher.exe не найден. Запустите игру или выберите другой процесс.";
    el("inspectButton").disabled = true;
    el("startButton").disabled = true;
  }
}

async function refreshProcesses() {
  try {
    state.processes = await invoke("get_processes");
    updateProcessOptions();
    if (state.selectedPid) await inspectTarget();
    else {
      el("processMeta").classList.remove("ready");
      setStatus("Процесс не найден");
    }
  } catch (error) {
    setStatus("Ошибка: " + error);
  }
}

function renderStaticInfo(info) {
  el("metaPid").textContent = info.processId;
  el("metaArch").textContent = info.architecture;
  el("metaAffinity").textContent = info.affinity;
  el("metaPriority").textContent = info.priority;
  el("metaLimit").textContent = info.addressSpaceLimit;
  el("metaOverrides").textContent = info.overrideFiles.length + " файлов";
  el("selectedPath").textContent = info.exePath;
  el("dllSummary").textContent = info.dlls.length + " модулей загружено · " + info.detectedHooks.length + " потенциальных хуков";
  el("dllList").innerHTML = "";
  for (const dll of info.dlls) {
    const tag = document.createElement("span");
    tag.className = "tag " + (info.detectedHooks.some(h => h.toLowerCase().includes(dll.toLowerCase())) ? "hook" : "");
    tag.textContent = dll;
    el("dllList").appendChild(tag);
  }
  if (info.detectedHooks.length) {
    for (const hook of info.detectedHooks) {
      const tag = document.createElement("span");
      tag.className = "tag hook";
      tag.textContent = hook;
      el("dllList").appendChild(tag);
    }
  }
  el("overrideSummary").textContent = info.overrideFiles.length ? "Обнаружено файлов: " + info.overrideFiles.length : "Файлы не найдены или каталог отсутствует";
  el("overrideList").textContent = info.overrideFiles.join("\n");
  if (!info.overrideFiles.length) el("overrideList").textContent = info.overridePath;
  el("processMeta").classList.add("ready");
}

async function inspectTarget() {
  if (!state.selectedPid) return;
  try {
    const info = await invoke("inspect_target", { pid: state.selectedPid });
    renderStaticInfo(info);
    setStatus("Процесс проверен", "online");
    await refreshOptimizationState();
  } catch (error) {
    el("selectedPath").textContent = String(error);
    setStatus("Не удалось прочитать процесс");
  }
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
  el("sampleValue").textContent = state.sampleCount + " точек";
  if (m.telemetryNote) el("captureNote").textContent = m.telemetryNote;
  state.stutters = m.stutterCount;
  state.samples.push({ fps: m.fps, frame: m.frametimeMs });
  if (state.samples.length > 180) state.samples.shift();
  drawChart();
}

function drawChart() {
  const canvas = el("chart");
  const ctx = canvas.getContext("2d");
  const width = canvas.clientWidth * devicePixelRatio;
  const height = 180 * devicePixelRatio;
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  ctx.clearRect(0, 0, width, height);
  const pad = 12 * devicePixelRatio;
  const innerW = width - pad * 2;
  const innerH = height - pad * 2;
  ctx.strokeStyle = "rgba(130,148,169,.14)";
  ctx.lineWidth = 1 * devicePixelRatio;
  for (let i = 0; i <= 4; i++) {
    const y = pad + innerH * i / 4;
    ctx.beginPath();
    ctx.moveTo(pad, y);
    ctx.lineTo(width - pad, y);
    ctx.stroke();
  }
  const validFps = state.samples.map(s => s.fps).filter(v => v !== null && Number.isFinite(v));
  const maxFps = Math.max(60, ...validFps, 60);
  const maxFrame = Math.max(30, ...state.samples.map(s => s.frame || 0));
  const drawLine = (key, max, stroke) => {
    ctx.beginPath();
    ctx.strokeStyle = stroke;
    ctx.lineWidth = 2 * devicePixelRatio;
    let started = false;
    state.samples.forEach((sample, index) => {
      const value = sample[key];
      if (value === null || value === undefined || !Number.isFinite(value)) return;
      const x = pad + innerW * (index / Math.max(1, state.samples.length - 1));
      const y = pad + innerH * (1 - Math.min(value / max, 1));
      if (!started) {
        ctx.moveTo(x, y);
        started = true;
      } else {
        ctx.lineTo(x, y);
      }
    });
    ctx.stroke();
  };
  drawLine("fps", maxFps, "#d4ab6c");
  drawLine("frame", maxFrame, "#72afd9");
}

async function refreshOptimizationState() {
  if (!state.selectedPid) return;
  try {
    const result = await invoke("get_optimization_state", { pid: state.selectedPid });
    state.optimizationActive = Boolean(result.active);
    el("optimizationStatus").textContent = result.message;
    el("optimizationStatus").classList.toggle("active", state.optimizationActive);
    setRecording(state.recording);
  } catch (error) {
    state.optimizationActive = false;
    el("optimizationStatus").textContent = String(error);
    setRecording(state.recording);
  }
}

async function optimizeSelected() {
  if (!state.selectedPid) return;
  el("optimizeButton").disabled = true;
  el("optimizationStatus").textContent = "Создание резервных копий и применение параметров...";
  try {
    const result = await invoke("optimize_process", { pid: state.selectedPid });
    state.optimizationActive = true;
    el("optimizationStatus").textContent = result.message + " Ядра: " + result.allowedCores + ". " + result.enginefixStatus + ". Профиль: " + result.profilePath;
    el("optimizationStatus").classList.add("active");
    await inspectTarget();
  } catch (error) {
    el("optimizationStatus").textContent = String(error);
  }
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
  try {
    const message = await invoke("start_recording", { pid: state.selectedPid });
    state.samples = [];
    state.sampleCount = 0;
    state.stutters = 0;
    el("analysisState").textContent = "Запись активна";
    el("analysisText").textContent = message;
    el("reportPaths").textContent = "";
    setRecording(true);
  } catch (error) {
    el("analysisText").textContent = String(error);
  }
}

async function stopRecording() {
  try {
    const result = await invoke("stop_recording");
    setRecording(false);
    el("analysisState").textContent = "Отчёт готов";
    el("analysisText").textContent = result.analysis;
    el("reportPaths").innerHTML = "";
    const report = document.createElement("div");
    report.textContent = "TXT: " + result.reportPath;
    const csv = document.createElement("div");
    csv.textContent = "CSV: " + result.metricsPath;
    el("reportPaths").append(report, csv);
  } catch (error) {
    el("analysisText").textContent = String(error);
    setRecording(false);
  }
}

el("refreshButton").addEventListener("click", refreshProcesses);
el("inspectButton").addEventListener("click", inspectTarget);
el("processSelect").addEventListener("change", async event => {
  const pid = Number(event.target.value);
  state.selectedPid = Number.isFinite(pid) && pid > 0 ? pid : null;
  const process = state.processes.find(p => p.pid === state.selectedPid);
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

listen("metrics", event => {
  state.sampleCount++;
  updateMetrics(event.payload);
});
listen("recording_finished", event => {
  const result = event.payload;
  el("analysisState").textContent = "Отчёт готов";
  el("analysisText").textContent = result.analysis;
});
listen("recording_error", event => {
  el("analysisText").textContent = String(event.payload);
  setRecording(false);
});

refreshProcesses();
setInterval(() => {
  if (!state.recording) refreshProcesses();
}, 5000);
window.addEventListener("resize", drawChart);