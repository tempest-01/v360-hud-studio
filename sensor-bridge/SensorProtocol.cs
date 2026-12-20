using System;
using System.Globalization;
using System.IO;
using System.Text;

internal sealed class SensorSnapshot
{
    internal double? cpuTemp;
    internal double? cpuLoad;
    internal string cpuName;
    internal double? gpuTemp;
    internal double? gpuLoad;
    internal double? gpuFanRpm;
    internal string gpuName;
    internal double? cpuFanRpm;
    internal double? sysFanRpm;
    internal double? pumpRpm;
    internal double? mbTemp;
    internal double? cpuPower;
    internal double? gpuPower;
    internal double? gpuMemUsedMb;
    internal double? gpuMemTotalMb;
    internal double? memUsedMb;
    internal double? memTotalMb;
    internal double? memPercent;
}

internal static class SensorProtocol
{
    internal static string CreateFixture(bool full, long? time = null)
    {
        var snapshot = full ? new SensorSnapshot
        {
            cpuTemp = 42.25,
            cpuLoad = 12.5,
            cpuName = "Fixture \"CPU\" \\ \n \u0001 \u6E29",
            gpuTemp = 51.75,
            gpuLoad = 52d,
            gpuFanRpm = 1500d,
            gpuName = "Fixture GPU",
            cpuFanRpm = 1200d,
            sysFanRpm = null,
            pumpRpm = 2200d,
            mbTemp = double.NaN,
            cpuPower = 37.5,
            gpuPower = 71.25,
            gpuMemUsedMb = 2304d,
            gpuMemTotalMb = 8192d,
            memUsedMb = 4096d,
            memTotalMb = 16384d,
            memPercent = 25d,
        } : new SensorSnapshot();
        return Encode(time ?? DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(), snapshot);
    }

    internal static void WriteAtomic(string path, string content)
    {
        string fullPath = Path.GetFullPath(path);
        Directory.CreateDirectory(Path.GetDirectoryName(fullPath));
        string temp = fullPath + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            using (var file = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            using (var writer = new StreamWriter(file, new UTF8Encoding(false)))
            {
                writer.Write(content);
            }
            if (File.Exists(fullPath)) File.Replace(temp, fullPath, null);
            else File.Move(temp, fullPath);
        }
        finally
        {
            if (File.Exists(temp)) File.Delete(temp);
        }
    }

    internal static string Encode(long timestamp, SensorSnapshot snapshot)
    {
        StringBuilder sb = new StringBuilder(1024);
        sb.Append('{');
        sb.Append("\"timestamp_ms\":").Append(
            timestamp.ToString(CultureInfo.InvariantCulture));
        sb.Append(',');
        AppendNumber(sb, "cpu_temp", snapshot.cpuTemp);
        sb.Append(',');
        AppendNumber(sb, "cpu_load", snapshot.cpuLoad);
        sb.Append(',');
        AppendString(sb, "cpu_name", snapshot.cpuName);
        sb.Append(',');
        AppendNumber(sb, "gpu_temp", snapshot.gpuTemp);
        sb.Append(',');
        AppendNumber(sb, "gpu_load", snapshot.gpuLoad);
        sb.Append(',');
        AppendNumber(sb, "gpu_fan_rpm", snapshot.gpuFanRpm);
        sb.Append(',');
        AppendString(sb, "gpu_name", snapshot.gpuName);
        sb.Append(',');
        AppendNumber(sb, "cpu_fan_rpm", snapshot.cpuFanRpm);
        sb.Append(',');
        AppendNumber(sb, "sys_fan_rpm", snapshot.sysFanRpm);
        sb.Append(',');
        AppendNumber(sb, "pump_rpm", snapshot.pumpRpm);
        sb.Append(',');
        AppendNumber(sb, "mb_temp", snapshot.mbTemp);
        sb.Append(',');
        AppendNumber(sb, "cpu_power", snapshot.cpuPower);
        sb.Append(',');
        AppendNumber(sb, "gpu_power", snapshot.gpuPower);
        sb.Append(',');
        AppendNumber(sb, "gpu_mem_used_mb", snapshot.gpuMemUsedMb);
        sb.Append(',');
        AppendNumber(sb, "gpu_mem_total_mb", snapshot.gpuMemTotalMb);
        sb.Append(',');
        AppendNumber(sb, "mem_used_mb", snapshot.memUsedMb);
        sb.Append(',');
        AppendNumber(sb, "mem_total_mb", snapshot.memTotalMb);
        sb.Append(',');
        AppendNumber(sb, "mem_percent", snapshot.memPercent);
        sb.Append('}');
        return sb.ToString();
    }

    private static void AppendNumber(StringBuilder sb, string key, double? value)
    {
        sb.Append('"').Append(key).Append("\":");
        if (value.HasValue && !double.IsNaN(value.Value) && !double.IsInfinity(value.Value))
        {
            sb.Append(value.Value.ToString("0.###", CultureInfo.InvariantCulture));
        }
        else
        {
            sb.Append("null");
        }
    }

    internal static void AppendString(StringBuilder sb, string key, string value)
    {
        sb.Append('"').Append(key).Append("\":\"");
        foreach (char c in value ?? string.Empty)
        {
            switch (c)
            {
                case '"': sb.Append("\\\""); break;
                case '\\': sb.Append("\\\\"); break;
                case '\n': sb.Append("\\n"); break;
                case '\r': sb.Append("\\r"); break;
                case '\t': sb.Append("\\t"); break;
                default:
                    if (c < 0x20)
                    {
                        sb.Append("\\u").Append(((int)c).ToString("x4", CultureInfo.InvariantCulture));
                    }
                    else
                    {
                        sb.Append(c);
                    }
                    break;
            }
        }
        sb.Append('"');
    }
}
