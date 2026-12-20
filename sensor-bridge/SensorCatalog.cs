using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;

// Same session, separately versioned: do not add fields to telemetry.json.
internal sealed class SensorCatalog
{
    private const int Limit = 2048;
    private const int ScanLimit = 8192;
    private const int LabelSize = 80;
    private readonly SortedDictionary<string, Observation> _rows =
        new SortedDictionary<string, Observation>(StringComparer.Ordinal);
    private readonly HashSet<string> _ambiguous = new HashSet<string>(StringComparer.Ordinal);
    private bool _truncated;

    // A run-local memo of strings only, never of a hardware object or a value.
    // At capacity, new identifiers still use the exact same digest directly.
    internal sealed class DigestMemo
    {
        internal const int Capacity = 256;
        private readonly Dictionary<string, string> _ids =
            new Dictionary<string, string>(StringComparer.Ordinal);

        internal string Key(SHA256 sha, string identifier)
        {
            string key;
            if (_ids.TryGetValue(identifier, out key)) return key;
            key = Digest(sha, identifier);
            if (_ids.Count < Capacity) _ids.Add(identifier, key);
            return key;
        }
    }

    internal sealed class Observation
    {
        internal readonly string Identifier, Hardware, Name, Kind;
        internal readonly double? Value;
        internal Observation(string id, string hardware, string name, string kind, double? value)
        { Identifier = id; Hardware = hardware; Name = name; Kind = kind; Value = value; }
    }

    internal static string PathFor(string compact) { return Path.ChangeExtension(compact, "sensors-v1.json"); }

    internal static void DeleteManagedFiles(string compact)
    {
        try { File.Delete(compact); }
        finally { File.Delete(PathFor(compact)); }
    }

    internal static SensorCatalog CollectNodes<T>(IEnumerable<T> roots, Func<T, T[]> children,
        Func<T, bool> updateOnce, Func<T, IEnumerable<Observation>> values, DigestMemo memo = null) where T : class
    {
        var result = new SensorCatalog();
        var visited = new HashSet<T>(BoardSensors.References<T>.Instance);
        var todo = new Queue<T>();
        foreach (var node in roots)
        {
            if (todo.Count == Limit) { result._truncated = true; break; }
            todo.Enqueue(node);
        }
        int scanned = 0;
        using (var sha = SHA256.Create())
        {
            while (todo.Count > 0)
            {
                var node = todo.Dequeue();
                if (node == null || !visited.Add(node)) continue;
                if (visited.Count > Limit) { result._truncated = true; break; }
                bool current = updateOnce(node);
                try
                {
                    foreach (var row in values(node))
                    {
                        if (++scanned > ScanLimit) { result._truncated = true; return result; }
                        result.Add(sha, row, current, memo);
                    }
                }
                catch (Exception) { result._truncated = true; }
                try
                {
                    foreach (var child in children(node) ?? new T[0])
                    {
                        if (todo.Count == Limit) { result._truncated = true; break; }
                        todo.Enqueue(child);
                    }
                }
                catch (Exception) { result._truncated = true; }
            }
        }
        return result;
    }

    private static string Digest(SHA256 sha, string identifier)
    {
        // Same UTF-8 bytes, SHA-256, and lowercase hex. Avoid intermediate
        // hyphenated and upper-case strings without changing identity.
        var bytes = sha.ComputeHash(Encoding.UTF8.GetBytes(identifier));
        const string digits = "0123456789abcdef";
        var hex = new char[bytes.Length * 2];
        for (int i = 0; i < bytes.Length; i++)
        {
            hex[2 * i] = digits[bytes[i] >> 4];
            hex[2 * i + 1] = digits[bytes[i] & 0x0f];
        }
        return new string(hex);
    }

    private void Add(SHA256 sha, Observation row, bool current, DigestMemo memo)
    {
        if (string.IsNullOrEmpty(row.Identifier) || row.Identifier.Length > 512) return;
        string key = memo == null ? Digest(sha, row.Identifier) : memo.Key(sha, row.Identifier);
        if (_ambiguous.Contains(key)) return;
        if (_rows.Remove(key)) { _ambiguous.Add(key); return; }
        if (_rows.Count == Limit) { _truncated = true; return; }
        double? v = row.Value;
        if (!current || (v.HasValue && (double.IsNaN(v.Value) || double.IsInfinity(v.Value)
            || Math.Abs(v.Value) > 1e18))) v = null;
        _rows.Add(key, new Observation("", Label(row.Hardware, "Unknown hardware"), Label(row.Name, "Unnamed sensor"),
            row.Kind, v));
    }

    private static string Label(string input, string fallback)
    {
        input = input ?? "";
        if (input.Length > 0 && input.Length <= LabelSize && input[0] != ' ' && input[input.Length - 1] != ' ')
        {
            int i = 0;
            // Printable ASCII cannot be rewritten by the existing label rules.
            while (i < input.Length && input[i] >= ' ' && input[i] <= '~') i++;
            if (i == input.Length) return input;
        }
        var sb = new StringBuilder(LabelSize);
        for (int i = 0; i < input.Length && i < LabelSize * 2 && sb.Length < LabelSize; i++)
        {
            char c = input[i];
            if (char.IsHighSurrogate(c) && i + 1 < input.Length && char.IsLowSurrogate(input[i + 1]))
            {
                if (sb.Length + 2 > LabelSize) break;
                sb.Append(c).Append(input[++i]);
            }
            else if (char.IsControl(c) || char.IsSurrogate(c) || char.GetUnicodeCategory(c) == UnicodeCategory.Format)
                sb.Append(' ');
            else sb.Append(c);
        }
        string label = sb.ToString().Trim();
        return label.Length == 0 ? fallback : label;
    }

    internal string Encode(long stamp)
    {
        var sb = new StringBuilder();
        sb.Append("{\"version\":1,\"timestamp_ms\":").Append(stamp.ToString(CultureInfo.InvariantCulture))
            .Append(",\"partial\":").Append(_truncated || _ambiguous.Count != 0 ? "true" : "false").Append(",\"sensors\":[");
        bool first = true;
        foreach (var entry in _rows)
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append('{');
            SensorProtocol.AppendString(sb, "id", entry.Key); sb.Append(',');
            SensorProtocol.AppendString(sb, "hardware", entry.Value.Hardware); sb.Append(',');
            SensorProtocol.AppendString(sb, "name", entry.Value.Name); sb.Append(',');
            SensorProtocol.AppendString(sb, "kind", entry.Value.Kind); sb.Append(",\"value\":")
                .Append(entry.Value.Value.HasValue ? entry.Value.Value.Value.ToString("R", CultureInfo.InvariantCulture) : "null");
            sb.Append('}');
        }
        return sb.Append("]}").ToString();
    }

    internal static string Fixture(long stamp)
    {
        var a = new object(); var b = new object(); var c = new object();
        return CollectNodes(new[] { a, b }, node => node == a ? new[] { b, c } : new[] { a },
            node => node != c, node => node == a ? new[] {
                new Observation("/fixture/voltage/0", "主板 \"T\" 🧪", "Vcore", "Voltage", 1.125),
                new Observation("/fixture/fan/0", "主板", "FANIN2", "Fan", 0),
                new Observation("/fixture/bad", "主板", "Nonfinite", "Temperature", double.PositiveInfinity),
                new Observation("/fixture/a", "Foo", "Duplicate A", "Clock", 42),
            } : node == b ? new[] {
                new Observation("/fixture/a", "Bar", "Duplicate B", "Clock", 11),
                new Observation("/fixture/unknown", "Board", "Unsupported", "FixtureKind", 10),
            } : new[] {
                new Observation("/fixture/stale", "Chip", "Failed update", "Temperature", 54),
            }).Encode(stamp);
    }
}
