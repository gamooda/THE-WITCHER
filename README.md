# Witcher Profiler

A Windows desktop profiler for The Witcher: Enhanced Edition (`witcher.exe`). The application uses ETW frame timing through PresentMon, Windows process counters, CPU sampling, GPU telemetry through NVML and Windows GPU performance counters, and generates a TXT report plus a raw CSV for each recording session.

The portable release contains `WitcherProfiler.exe` and `PresentMon.exe`. Run the profiler with administrator privileges or add the account to the Windows Performance Log Users group to allow ETW capture. If ETW access is unavailable, process, memory, CPU and disk metrics continue to be recorded while frame metrics remain unavailable.

NVIDIA GPU utilization, memory and graphics clock are available through NVML when the driver exposes them. WMI GPU performance counters are used where available for per-process engine utilization and memory. Unsupported hardware counters are displayed as unavailable rather than estimated.

Recordings are saved in `logs` beside the executable.