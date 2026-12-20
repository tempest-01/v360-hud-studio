using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;
using System.Text;

// Board labels are logical roles, not generic SuperIO channel numbers.
internal static class BoardSensors
{
    internal sealed class Signal
    {
        internal readonly string Name;
        internal readonly bool Fan;
        internal readonly double? Value;
        internal Signal(string name, bool fan, double? value) { Name = name; Fan = fan; Value = value; }
    }

    internal sealed class Result
    {
        internal double? Temperature;
        internal double? CpuFan;
        internal double? SystemFan;
        internal double? Pump;
    }

    internal sealed class References<T> : IEqualityComparer<T> where T : class
    {
        internal static readonly References<T> Instance = new References<T>();
        public bool Equals(T x, T y) { return ReferenceEquals(x, y); }
        public int GetHashCode(T item) { return RuntimeHelpers.GetHashCode(item); }
    }

    internal static Result Collect<T>(T root, Func<T, IEnumerable<T>> children,
        Func<T, bool> update, Func<T, IEnumerable<Signal>> read) where T : class
    {
        var seen = new HashSet<T>(References<T>.Instance);
        var pending = new Stack<T>();
        var observations = new List<Signal>();
        if (root != null) pending.Push(root);
        while (pending.Count != 0)
        {
            var node = pending.Pop();
            if (node == null || !seen.Add(node)) continue;
            // Sensors must come from an update this round, not cached values after a failed update.
            if (update(node))
            {
                try { observations.AddRange(read(node)); }
                catch (Exception) { /* a disappearing device is unavailable this round */ }
            }
            // A failed parent does not imply its independently accessible children failed.
            try { foreach (var child in children(node)) pending.Push(child); }
            catch (Exception) { /* a disappearing subtree is unavailable this round */ }
        }
        return new Result
        {
            Temperature = Select(observations, false, "Motherboard", "Mainboard", "System", "System #1"),
            CpuFan = Select(observations, true, "CPU Fan", "CPU Fan #1"),
            SystemFan = Select(observations, true, "System Fan", "SYS Fan", "Chassis Fan", "CHA Fan",
                "System Fan #1", "SYS Fan #1", "Chassis Fan #1", "CHA Fan #1",
                "System Fan #2", "SYS Fan #2", "Chassis Fan #2", "CHA Fan #2"),
            Pump = Select(observations, true, "AIO Pump", "Water Pump", "W Pump", "Pump Fan", "Pump Fan #1", "Pump"),
        };
    }

    private static double? Select(List<Signal> fields, bool fan, params string[] names)
    {
        foreach (var name in names)
        {
            var key = Normalize(name);
            double? found = null;
            int matches = 0;
            bool ambiguous = false;
            foreach (var field in fields)
            {
                if (field.Fan != fan || Normalize(field.Name) != key ||
                    !field.Value.HasValue || double.IsNaN(field.Value.Value) || double.IsInfinity(field.Value.Value) ||
                    (fan ? field.Value.Value < 0 : field.Value.Value <= 0)) continue;
                matches++;
                if (matches > 1) ambiguous = true;
                found = field.Value;
            }
            // An ambiguous preferred label may still have a uniquely labelled alternative.
            if (found.HasValue && !ambiguous) return found;
        }
        return null;
    }

    private static string Normalize(string value)
    {
        var key = new StringBuilder();
        foreach (var c in value ?? string.Empty)
            if (char.IsLetterOrDigit(c)) key.Append(char.ToUpperInvariant(c));
        return key.ToString();
    }

    private sealed class FixtureNode
    {
        internal readonly List<FixtureNode> Children = new List<FixtureNode>();
        internal readonly List<Signal> Signals = new List<Signal>();
        internal bool Healthy = true;
        internal int Updates;
    }

    internal static void AssertFixture()
    {
        var root = new FixtureNode();
        var chip = new FixtureNode();
        var nested = new FixtureNode();
        var fault = new FixtureNode { Healthy = false };
        root.Children.AddRange(new[] { chip, fault, chip });
        chip.Children.AddRange(new[] { nested, root }); // duplicate and cycle
        fault.Children.Add(nested);
        chip.Signals.AddRange(new[] {
            new Signal("CPU_FAN1", true, 840),
            new Signal("FANIN3", true, 4600),
            new Signal("Temperature 1", false, 77),
            new Signal("CPU", false, 91),
        });
        nested.Signals.AddRange(new[] {
            new Signal("System #1", false, 36),
            new Signal("SYS_FAN2", true, 0), // real stopped fan, not unknown
        });
        fault.Signals.Add(new Signal("AIO Pump", true, 7000)); // stale after update failure
        Func<FixtureNode, bool> update = node => { node.Updates++; return node.Healthy; };
        var first = Collect(root, n => n.Children, update, n => n.Signals);
        if (root.Updates != 1 || chip.Updates != 1 || nested.Updates != 1 || fault.Updates != 1 ||
            first.Temperature != 36 || first.CpuFan != 840 || first.SystemFan != 0 || first.Pump != null)
            throw new InvalidOperationException("board subtree, distinct updates or unspecified fan mapping failed");
        nested.Signals.Add(new Signal("AIO_PUMP", true, 1800));
        var second = Collect(root, n => n.Children, update, n => n.Signals);
        if (second.Pump != 1800) throw new InvalidOperationException("explicit pump mapping failed");
        chip.Signals.Add(new Signal("AIO_PUMP", true, 3300));
        var third = Collect(root, n => n.Children, update, n => n.Signals);
        if (third.Pump != null) throw new InvalidOperationException("ambiguous pump was assigned");
    }
}
