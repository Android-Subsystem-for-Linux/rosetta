using System;
using System.Collections.Generic;
using System.Threading;

internal sealed class FinalizableItem {
    public static int FinalizedCount;
    ~FinalizableItem() {
        Interlocked.Increment(ref FinalizedCount);
    }
}

internal static class Program {
    private static int Main() {
        string arch = IntPtr.Size == 8 ? "x64" : "x86";
        string clr = Environment.Version.ToString();
        bool jitOk = false;
        bool sehOk = false;
        bool gcOk = false;
        bool syncOk = false;
        int sum = 0;

        try {
            var nums = new List<int>();
            for (int i = 1; i <= 100; i++) {
                nums.Add(i);
            }
            foreach (int n in nums) {
                sum += n;
            }
            jitOk = sum == 5050;

            try {
                string s = null;
                int _ = s.Length;
            } catch (NullReferenceException) {
                sehOk = true;
            }

            CreateGarbage();
            GC.Collect();
            GC.WaitForPendingFinalizers();
            GC.Collect();
            gcOk = Interlocked.CompareExchange(ref FinalizableItem.FinalizedCount, 0, 0) > 0;

            var gate = new ManualResetEvent(false);
            var sem = new SemaphoreSlim(0, 2);
            int workerValue = 0;
            var worker = new Thread(() => {
                if (gate.WaitOne(5000)) {
                    workerValue = 42;
                    sem.Release();
                }
            });
            worker.Start();
            gate.Set();
            syncOk = sem.Wait(5000) && worker.Join(5000) && workerValue == 42;
            sem.Dispose();
            gate.Close();
        } catch (Exception ex) {
            Console.WriteLine(
                "{\"check\":\"mono\",\"arch\":\"" + arch +
                "\",\"ptr_bytes\":" + IntPtr.Size +
                ",\"clr\":\"" + EscapeJson(clr) +
                "\",\"error\":\"" + EscapeJson(ex.GetType().Name + ": " + ex.Message) +
                "\",\"status\":\"fail\"}"
            );
            return 1;
        }

        bool ok = jitOk && sehOk && gcOk && syncOk;
        Console.WriteLine(
            "{\"check\":\"mono\",\"arch\":\"" + arch +
            "\",\"ptr_bytes\":" + IntPtr.Size +
            ",\"clr\":\"" + EscapeJson(clr) +
            "\",\"sum\":" + sum +
            ",\"seh_ok\":" + (sehOk ? "true" : "false") +
            ",\"gc_ok\":" + (gcOk ? "true" : "false") +
            ",\"sync_ok\":" + (syncOk ? "true" : "false") +
            ",\"status\":\"" + (ok ? "pass" : "fail") + "\"}"
        );
        return ok ? 0 : 1;
    }

    private static void CreateGarbage() {
        for (int i = 0; i < 64; i++) {
            var _ = new FinalizableItem();
        }
    }

    private static string EscapeJson(string s) {
        if (string.IsNullOrEmpty(s)) {
            return "";
        }
        var sb = new System.Text.StringBuilder(s.Length);
        foreach (char c in s) {
            switch (c) {
                case '\\': sb.Append("\\\\"); break;
                case '"': sb.Append("\\\""); break;
                case '\b': sb.Append("\\b"); break;
                case '\f': sb.Append("\\f"); break;
                case '\n': sb.Append("\\n"); break;
                case '\r': sb.Append("\\r"); break;
                case '\t': sb.Append("\\t"); break;
                default:
                    if (c < 0x20) {
                        sb.Append("\\u");
                        sb.Append(((int)c).ToString("x4"));
                    } else {
                        sb.Append(c);
                    }
                    break;
            }
        }
        return sb.ToString();
    }
}
