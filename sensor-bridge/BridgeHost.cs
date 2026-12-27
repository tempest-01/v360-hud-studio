using System;
using System.Globalization;
using System.IO;
using System.Runtime.CompilerServices;

// The CLI must not initialise SensorCollector before an explicit local command.
internal static class BridgeHost
{
    private const int InvalidArguments = 64;
    private const int RuntimeError = 1;

    private static int Main(string[] args)
    {
        try
        {
            if (args.Length == 1 && (args[0] == "--help" || args[0] == "--version"))
            {
                Console.WriteLine("Valkyrie HUD sensor bridge 0.4.0-preview.4 (LHM 0.9.6, x64, local review only)");
                Console.WriteLine("--contract-fixture <full|empty> [absolute-json-path] is a hardware-free check.");
                Console.WriteLine("--contract-catalog-fixture is a hardware-free expanded sensor check.");
                Console.WriteLine("This independent candidate does not install drivers or attach to Core.");
                return 0;
            }

            if ((args.Length == 2 || args.Length == 3) && args[0] == "--contract-fixture")
            {
                if (args[1] != "full" && args[1] != "empty") return InvalidArguments;
                string fixture = SensorProtocol.CreateFixture(args[1] == "full");
                if (args.Length == 2)
                {
                    Console.OutputEncoding = new System.Text.UTF8Encoding(false);
                    Console.WriteLine(fixture);
                }
                else
                {
                    if (!IsAbsoluteJsonPath(args[2])) return InvalidArguments;
                    SensorProtocol.WriteAtomic(args[2], fixture);
                }
                return 0;
            }


            if (args.Length == 1 && args[0] == "--contract-board-fixture")
            {
                BoardSensors.AssertFixture();
                Console.WriteLine("PASS managed board subtree, current updates and fan role mapping");
                return 0;
            }
            if ((args.Length == 1 || args.Length == 2) && args[0] == "--contract-catalog-fixture")
            {
                string fixture = SensorCatalog.Fixture(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds());
                if (args.Length == 2)
                {
                    if (!IsAbsoluteJsonPath(args[1])) return InvalidArguments;
                    SensorProtocol.WriteAtomic(args[1], fixture);
                }
                else
                {
                    Console.OutputEncoding = new System.Text.UTF8Encoding(false);
                    Console.WriteLine(fixture);
                }
                return 0;
            }
            if (args.Length == 1 && args[0] == "--managed-protocol")
            {
                Console.WriteLine("VALKYRIE-MANAGED-1");
                return 0;
            }
            if (args.Length == 3 && args[0] == "--managed-fixture" && Console.IsInputRedirected &&
                (args[1] == "full" || args[1] == "empty") && IsAbsoluteJsonPath(args[2]))
            {
                using (var stop = new System.Threading.ManualResetEventSlim(false))
                {
                    WatchInput(stop);
                    try
                    {
                        while (!stop.IsSet)
                        {
                            long stamp = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
                            SensorProtocol.WriteAtomic(SensorCatalog.PathFor(args[2]),
                                args[1] == "full" ? SensorCatalog.Fixture(stamp) : new SensorCatalog().Encode(stamp));
                            SensorProtocol.WriteAtomic(args[2], SensorProtocol.CreateFixture(args[1] == "full", stamp));
                            stop.Wait(1000);
                        }
                        return 0;
                    }
                    finally { SensorCatalog.DeleteManagedFiles(args[2]); }
                }
            }

            if (args.Length == 2 && args[0] == "--sample-to-pipe")
            {
                string name = args[1];
                if (!System.Text.RegularExpressions.Regex.IsMatch(name, @"\Av360-rc1-[0-9]+-[0-9]+\z"))
                    return InvalidArguments;
#if !BRIDGE_CONTRACT_ONLY
                using (var pipe = new System.IO.Pipes.NamedPipeClientStream(".", name,
                    System.IO.Pipes.PipeDirection.Out, System.IO.Pipes.PipeOptions.None,
                    System.Security.Principal.TokenImpersonationLevel.Anonymous))
                {
                    pipe.Connect(5000);
                    var writer = new StreamWriter(pipe, new System.Text.UTF8Encoding(false), 8192, true);
                    try { return SensorCollector.Run(null, 1, false, writer); }
                    finally
                    {
                        // Closing the controller is the session stop signal. A second flush
                        // during Dispose can encounter the same broken pipe after a clean stop.
                        try { writer.Dispose(); } catch (IOException) { }
                    }
                }
#else
                return InvalidArguments;
#endif
            }
            int interval;
            // A bounded local A/B check. No paths or commands are accepted here.
            if (args.Length == 1 && args[0] == "--probe-coverage")
                return RunSensors(null, 1, false);

            if (args.Length == 3 && (args[0] == "--run-sensors" ||
                (args[0] == "--run-managed-sensors" && Console.IsInputRedirected)) &&
                IsAbsoluteJsonPath(args[1]) &&
                int.TryParse(args[2], NumberStyles.None, CultureInfo.InvariantCulture, out interval) &&
                interval >= 1 && interval <= 60)
            {
                return RunSensors(args[1], interval, args[0] == "--run-managed-sensors");
            }

            Console.Error.WriteLine("No hardware collection started. Use --help for the local candidate.");
            return InvalidArguments;
        }
        catch (UnauthorizedAccessException ex)
        {
            Console.Error.WriteLine("Bridge access denied: " + ex.Message);
            return 3;
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine("Bridge failed: " + ex.GetType().Name + ": " + ex.Message);
            return RuntimeError;
        }
    }

    private static bool IsAbsoluteJsonPath(string value)
    {
        // Use a drive-rooted path; no relative, drive-relative, UNC or device paths.
        if (value.Length <= 7 || value[1] != ':' || (value[2] != '\\' && value[2] != '/')) return false;
        char drive = char.ToUpperInvariant(value[0]);
        if (drive < 'A' || drive > 'Z') return false;
        try
        {
            return string.Equals(Path.GetExtension(Path.GetFullPath(value)), ".json", StringComparison.OrdinalIgnoreCase);
        }
        catch (Exception ex) when (ex is ArgumentException || ex is NotSupportedException || ex is PathTooLongException)
        {
            return false;
        }
    }


    internal static void WatchInput(System.Threading.ManualResetEventSlim stop)
    {
        var reader = new System.Threading.Thread(() =>
        {
            try
            {
                string line;
                while ((line = Console.ReadLine()) != null)
                    if (line == "stop") break;
            }
            catch (IOException) { }
            finally
            {
                try { stop.Set(); }
                catch (ObjectDisposedException) { }
            }
        });
        reader.IsBackground = true;
        reader.Start();
    }

    // NoInlining prevents the runtime from resolving the acquisition type when only running a fixture.
    [MethodImpl(MethodImplOptions.NoInlining)]
    private static int RunSensors(string path, int interval, bool managed)
    {
#if BRIDGE_CONTRACT_ONLY
        Console.Error.WriteLine("This build contains only the offline contract.");
        return InvalidArguments;
#else
        return SensorCollector.Run(path, interval, managed);
#endif
    }
}
