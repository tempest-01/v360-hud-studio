using System;
using System.Collections.Generic;
using System.Threading;
using LibreHardwareMonitor.Hardware;

// Sensor selection follows the DSH-authored AIO-HUD / Valkyrie stage-2 source.
// The original historical artifact remains unchanged in runtime/lhm/.
internal static class SensorCollector
{
    private static Computer _computer;


    internal static int Run(string outputPath, int intervalSeconds, bool managed, System.IO.StreamWriter pipe = null)
    {
        using (var stop = new ManualResetEventSlim(false))
        {
            ConsoleCancelEventHandler cancel = (sender, e) => { e.Cancel = true; stop.Set(); };
            bool interactive = !managed && pipe == null && outputPath != null;
            if (interactive) Console.CancelKeyPress += cancel;
            if (managed) BridgeHost.WatchInput(stop);
            try
            {
                if (stop.IsSet) return 0;
                _computer = new Computer();
                _computer.IsCpuEnabled = true;
                _computer.IsGpuEnabled = true;
                _computer.IsMemoryEnabled = true;
                _computer.IsMotherboardEnabled = true;
                _computer.IsStorageEnabled = false;
                _computer.IsNetworkEnabled = false;
                _computer.IsControllerEnabled = false;
                _computer.IsPowerMonitorEnabled = false;
                _computer.IsPsuEnabled = false;
                _computer.IsBatteryEnabled = false;
                _computer.Open();
                Console.WriteLine("LHM sensor collection is running locally.");
                var catalogueIds = managed || pipe != null ? new SensorCatalog.DigestMemo() : null;
                // With no output path the only result is an availability bitset.
                // Never persist readings or expose device names during a privilege comparison.
                if (outputPath == null && pipe == null)
                {
                    int mask = 0;
                    for (int tick = 0; tick < 4; tick++)
                    {
                        string unused;
                        int coverage;
                        BuildSnapshot(null, out unused, out coverage);
                        mask |= coverage;
                        if (tick < 3) stop.Wait(1000);
                    }
                    return 0x36000000 | mask;
                }
                while (!stop.IsSet)
                {
                    try
                    {
                        // Write the optional catalogue before the legacy snapshot publishes this tick.
                        string catalog;
                        string compact = BuildSnapshot(catalogueIds, out catalog, out _);
                        if (pipe != null)
                        {
                            // One-way telemetry only. The regular editor owns all file writes.
                            pipe.WriteLine(catalog ?? "null");
                            pipe.WriteLine(compact);
                            pipe.Flush();
                            stop.Wait(intervalSeconds * 1000);
                            continue;
                        }
                        if (managed && catalog != null)
                        {
                            try { SensorProtocol.WriteAtomic(SensorCatalog.PathFor(outputPath), catalog); }
                            catch (Exception ex) when (ex is System.IO.IOException || ex is UnauthorizedAccessException)
                            { Console.Error.WriteLine("Sensor catalog write failed: " + ex.Message); }
                        }
                        SensorProtocol.WriteAtomic(outputPath, compact);
                    }
                    catch (Exception ex) when (ex is System.IO.IOException || ex is UnauthorizedAccessException)
                    {
                        if (pipe != null) return 0; // controller closed: no orphan
                        Console.Error.WriteLine("Snapshot write failed: " + ex.Message);
                    }
                    stop.Wait(intervalSeconds * 1000);
                }
                return 0;
            }
            finally
            {
                if (interactive) Console.CancelKeyPress -= cancel;
                try { if (_computer != null) _computer.Close(); }
                finally
                {
                    if (managed) SensorCatalog.DeleteManagedFiles(outputPath);
                }
            }
        }
    }

    private static string BuildSnapshot(SensorCatalog.DigestMemo catalogueIds, out string catalog, out int coverage)
    {
        // LHM returns a locked current snapshot of its groups; removed devices are not retained.
        IList<IHardware> snapshot = _computer.Hardware;

        double? cpuTemp = null;
        double? cpuLoad = null;
        string cpuName = "";
        double? gpuTemp = null;
        double? gpuLoad = null;
        double? gpuFanRpm = null;
        string gpuName = "";
        double? cpuFanRpm = null;
        double? sysFanRpm = null;
        double? pumpRpm = null;
        double? mbTemp = null;
        double? cpuPower = null;
        double? gpuPower = null;
        double? gpuMemUsedMb = null;
        double? gpuMemTotalMb = null;
        double? memUsedMb = null;
        double? memTotalMb = null;
        double? memPercent = null;

        IHardware discreteGpu = null;
        IHardware integratedGpu = null;
        IHardware motherboard = null;

        var updated = new Dictionary<IHardware, bool>(BoardSensors.References<IHardware>.Instance);
        Func<IHardware, bool> updateOnce = hardware =>
        {
            bool current;
            if (updated.TryGetValue(hardware, out current)) return current;
            try { hardware.Update(); current = true; }
            catch (Exception) { current = false; }
            updated.Add(hardware, current);
            return current;
        };
        foreach (IHardware hardware in snapshot)
        {
            bool healthy = updateOnce(hardware);

            switch (hardware.HardwareType)
            {
                case HardwareType.Cpu:
                    cpuName = hardware.Name;
                    if (healthy && !cpuTemp.HasValue)
                    {
                        double? picked = PickTemperature(hardware, "Core (Tctl/Tdie)", "Package",
                            "CCDs Max (Tdie)", "CCD1 (Tdie)");
                        // A SuperIO temperature of exactly 0 means "unreadable",
                        // not a real reading. Report null instead.
                        if (picked.HasValue && picked.Value > 0.0)
                        {
                            cpuTemp = picked;
                        }
                    }
                    if (!cpuLoad.HasValue)
                    {
                        cpuLoad = PickLoad(hardware, "CPU Total");
                    }
                    if (healthy && !cpuPower.HasValue)
                    {
                        double? picked = PickPower(hardware, "Package", "CPU Package", "CPU Total");
                        // SuperIO power of exactly 0 means "unreadable" without
                        // administrator rights. Report null instead.
                        if (picked.HasValue && picked.Value > 0.0)
                        {
                            cpuPower = picked;
                        }
                    }
                    break;

                case HardwareType.GpuNvidia:
                    if (healthy) discreteGpu = hardware;
                    break;

                case HardwareType.GpuAmd:
                    if (healthy) integratedGpu = hardware;
                    break;

                case HardwareType.Motherboard:
                    motherboard = hardware;
                    break;
            }
        }

        // Prefer the discrete GPU; fall back to the integrated one.
        foreach (IHardware gpu in new[] { discreteGpu, integratedGpu })
        {
            if (gpu == null)
            {
                continue;
            }
            gpuName = gpu.Name;
            if (!gpuTemp.HasValue)
            {
                gpuTemp = PickTemperature(gpu, "GPU Core", "GPU Hot Spot", "GPU Package");
            }
            if (!gpuLoad.HasValue)
            {
                gpuLoad = PickLoad(gpu, "GPU Core", "GPU Total");
            }
            if (!gpuFanRpm.HasValue)
            {
                gpuFanRpm = PickFan(gpu, "GPU Fan 1", "Fan 1", "GPU Fan");
            }
            if (!gpuPower.HasValue)
            {
                gpuPower = PickPower(gpu, "GPU Package", "GPU Power", "GPU Total");
            }
            if (!gpuMemUsedMb.HasValue)
            {
                gpuMemUsedMb = PickSmallData(gpu, "GPU Memory Used", "D3D Dedicated Memory Used",
                    "Shared Memory Used", "Memory Used");
            }
            if (!gpuMemTotalMb.HasValue)
            {
                gpuMemTotalMb = PickSmallData(gpu, "GPU Memory Total", "D3D Dedicated Memory Total",
                    "Shared Memory Total", "Memory Total");
            }
            if (gpuTemp.HasValue && gpuLoad.HasValue)
            {
                break;
            }
        }

        if (motherboard != null)
        {
            var board = BoardSensors.Collect(motherboard, node => node.SubHardware, updateOnce,
                node =>
                {
                    var signals = new List<BoardSensors.Signal>();
                    foreach (ISensor sensor in node.Sensors)
                    {
                        if (sensor.SensorType != SensorType.Fan && sensor.SensorType != SensorType.Temperature) continue;
                        signals.Add(new BoardSensors.Signal(sensor.Name,
                            sensor.SensorType == SensorType.Fan, sensor.Value));
                    }
                    return signals;
                });
            mbTemp = board.Temperature;
            cpuFanRpm = board.CpuFan;
            sysFanRpm = board.SystemFan;
            pumpRpm = board.Pump;
        }

        foreach (IHardware memory in snapshot)
        {
            try
            {
                if (memory.HardwareType != HardwareType.Memory)
                {
                    continue;
                }
                if (memory.Name == "Virtual Memory")
                {
                    // "Virtual Memory" reports committed memory, not the
                    // installed size. Skip it for size readings.
                    continue;
                }
                if (!updateOnce(memory)) continue;
                if (!memPercent.HasValue)
                {
                    memPercent = PickLoad(memory, "Memory");
                }
                // The LHM memory sensors report gibibytes, and there is no
                // "Memory Total" sensor: the total is used + available.
                if (!memUsedMb.HasValue)
                {
                    double? usedGb = PickData(memory, "Memory Used", "Used Memory", "Used");
                    double? availGb = PickData(memory, "Memory Available", "Available Memory");
                    if (usedGb.HasValue)
                    {
                        memUsedMb = usedGb.Value * 1024.0;
                        if (availGb.HasValue)
                        {
                            memTotalMb = (usedGb.Value + availGb.Value) * 1024.0;
                        }
                    }
                }
            }
            catch (Exception)
            {
                // A single flaky component must not stop the whole snapshot.
            }
        }

        var expanded = catalogueIds == null ? null : SensorCatalog.CollectNodes(snapshot,
            node => node.SubHardware, updateOnce, ReadCatalogSensors, catalogueIds);
        long stamp = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        catalog = expanded?.Encode(stamp);
        coverage = 0;
        double?[] fields = { cpuTemp, cpuLoad, cpuPower, gpuTemp, gpuLoad, gpuPower,
            gpuFanRpm, cpuFanRpm, sysFanRpm, pumpRpm, mbTemp, gpuMemUsedMb,
            gpuMemTotalMb, memPercent, memUsedMb, memTotalMb };
        for (int i = 0; i < fields.Length; i++)
            if (fields[i] is double v && !double.IsNaN(v) && !double.IsInfinity(v))
                coverage |= 1 << i;
        return SensorProtocol.Encode(stamp, new SensorSnapshot
        {
            cpuTemp = cpuTemp,
            cpuLoad = cpuLoad,
            cpuName = cpuName,
            gpuTemp = gpuTemp,
            gpuLoad = gpuLoad,
            gpuFanRpm = gpuFanRpm,
            gpuName = gpuName,
            cpuFanRpm = cpuFanRpm,
            sysFanRpm = sysFanRpm,
            pumpRpm = pumpRpm,
            mbTemp = mbTemp,
            cpuPower = cpuPower,
            gpuPower = gpuPower,
            gpuMemUsedMb = gpuMemUsedMb,
            gpuMemTotalMb = gpuMemTotalMb,
            memUsedMb = memUsedMb,
            memTotalMb = memTotalMb,
            memPercent = memPercent,
        });
    }

    private static IEnumerable<SensorCatalog.Observation> ReadCatalogSensors(IHardware node)
    {
        foreach (ISensor sensor in node.Sensors)
        {
            // The managed HUD uses current readings, not LHM's in-process trend list.
            // Disable only this bridge instance's history for sensors observed in the catalogue.
            // The pinned LHM API leaves Value and min/max unchanged; new sensors
            // enter this same path, and already-disabled sensors are not reset.
            if (sensor.ValuesTimeWindow != TimeSpan.Zero) sensor.ValuesTimeWindow = TimeSpan.Zero;
            // Value only: do not inspect or call ISensor.Control, IParameter or any hardware write path.
            yield return new SensorCatalog.Observation(sensor.Identifier.ToString(), node.Name,
                sensor.Name, sensor.SensorType.ToString(), sensor.Value);
        }
    }

    private static double? PickTemperature(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.Temperature, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        // Fall back to the first temperature sensor that reports a real value.
        foreach (ISensor sensor in hardware.Sensors)
        {
            if (sensor.SensorType != SensorType.Temperature)
            {
                continue;
            }
            if (sensor.Value.HasValue)
            {
                return sensor.Value;
            }
        }
        return null;
    }

    private static double? PickLoad(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.Load, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        return null;
    }

    private static double? PickPower(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.Power, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        foreach (ISensor sensor in hardware.Sensors)
        {
            if (sensor.SensorType != SensorType.Power)
            {
                continue;
            }
            if (sensor.Value.HasValue)
            {
                return sensor.Value;
            }
        }
        return null;
    }

    private static double? PickSmallData(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.SmallData, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        foreach (ISensor sensor in hardware.Sensors)
        {
            if (sensor.SensorType != SensorType.SmallData)
            {
                continue;
            }
            if (sensor.Value.HasValue)
            {
                return sensor.Value;
            }
        }
        return null;
    }

    private static double? PickData(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.Data, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        foreach (ISensor sensor in hardware.Sensors)
        {
            if (sensor.SensorType != SensorType.Data)
            {
                continue;
            }
            if (sensor.Value.HasValue)
            {
                return sensor.Value;
            }
        }
        return null;
    }

    private static double? PickFan(IHardware hardware, params string[] preferred)
    {
        foreach (string name in preferred)
        {
            double? value = SensorValue(hardware, SensorType.Fan, name);
            if (value.HasValue)
            {
                return value;
            }
        }
        return null;
    }

    private static double? SensorValue(IHardware hardware, SensorType type, string name)
    {
        foreach (ISensor sensor in hardware.Sensors)
        {
            if (sensor.SensorType == type &&
                string.Equals(sensor.Name, name, StringComparison.OrdinalIgnoreCase) &&
                sensor.Value.HasValue)
            {
                return sensor.Value;
            }
        }
        return null;
    }
}
