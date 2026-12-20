#!/usr/bin/env python3
"""Real Windows/device-free portable-video tests. No external media downloads.

The fixtures are supplies, not product assets. Pass moving fabricated H.264,
HEVC, and over-4096-pixel-wide MOV/MP4 clips, plus a trusted local FFmpeg
used only to check the optional fallback. All launches run inside our scratch.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

def run_checked(args, temporary, env):
    result = subprocess.run([str(x) for x in args], cwd=temporary, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            timeout=30, creationflags=subprocess.CREATE_NO_WINDOW)
    log = result.stdout.decode("utf-8", errors="replace")
    if result.returncode:
        raise RuntimeError(f"process exited {result.returncode}: {log}")
    return log

def fingerprints(log):
    return re.findall(r"frame_hash=([0-9a-f]+)", log)

def snapshot(color, movie=None):
    nodes = [{"type":"rect","id":"identity","color":color,"width":480,"height":480}]
    videos = {}
    if movie:
        nodes += [{"type":"video","id":"clip","path":"sample.mp4",
                   "width":400,"height":400,"x":40,"y":40,"fit":"contain"}]
        videos["sample.mp4"] = movie.read_bytes().hex()
    return {"version":1,"jsonc":json.dumps({"version":1,"nodes":nodes}),"images":{},"videos":videos}

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--product-dir",type=Path,required=True)
    p.add_argument("--h264",type=Path,required=True)
    p.add_argument("--hevc",type=Path,required=True)
    p.add_argument("--over-wide",type=Path,required=True)
    p.add_argument("--ffmpeg",type=Path,required=True)
    args=p.parse_args()
    ffmpeg=args.ffmpeg.resolve(strict=True)
    csc=Path(os.environ["WINDIR"])/"Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    assert csc.is_file(), "a local test-only C# compiler is required for the child sentinel"
    with tempfile.TemporaryDirectory(prefix="hud-native-video-test-") as temp:
        work=Path(temp)
        cli=work/"valkyrie-hud.exe"
        shutil.copy2(args.product_dir/cli.name, cli)
        shutil.copytree(args.product_dir/"assets", work/"assets")
        conf=work/"config"
        conf.mkdir()
        env=os.environ.copy()
        env["PATH"]=str(Path(env["WINDIR"])/"System32")
        env["ProgramFiles"]=str(work/"no-global-optional-tools")
        env["VALKYRIE_TELEMETRY"]=str(work/"no-user-telemetry.json")
        env.pop("VALKYRIE_SENSOR_SESSION",None)
        env.pop("VALKYRIE_MANAGE_BRIDGE",None)
        env["VALKYRIE_FFMPEG"]=str(work/"ffmpeg-sentinel.exe")
        marker=work/"sentinel-ran.txt"
        env["HUD_TEST_SENTINEL"]=str(marker)
        source=work/"sentinel.cs"
        source.write_text('using System;using System.IO;class Sentinel{static int Main(){File.WriteAllText(Environment.GetEnvironmentVariable("HUD_TEST_SENTINEL"),"ran");return 5;}}')
        run_checked([csc,"/nologo","/target:exe",f"/out:{env['VALKYRIE_FFMPEG']}",source],work,env)
        active=conf/"applied-scene.json"
        def feed(s):
            replacement=conf/"candidate.json"
            replacement.write_text(json.dumps(s), encoding="utf-8")
            os.replace(replacement,active)
        def render(label, seconds=3):
            env["VALKYRIE_FRAME_DIR"]=str(work/label)
            return run_checked([cli,"frames",str(seconds)],work,env)
        for name, fixture in (("h264",args.h264),("hevc",args.hevc)):
            feed(snapshot("#102030",fixture))
            log=render(name,5)
            hashes=fingerprints(log)
            assert "HUD video decoder: Media Foundation" in log and "external FFmpeg" not in log, log
            assert not marker.exists(), "the explicitly configured executable was launched anyway"
            assert len(hashes)==20 and len(set(hashes))>=3, log
            print(f"PASS {name}: system first, installed sentinel not invoked, {len(hashes)} frames/{len(set(hashes))} variants")
        env["VALKYRIE_FFMPEG"]=str(ffmpeg)
        feed(snapshot("#102030",args.over_wide))
        log=render("fallback")
        assert "HUD video decoder: external FFmpeg" in log and len(set(fingerprints(log)))>=3,log
        print("PASS real optional external fallback when system size limit rejects the sample")
        env["VALKYRIE_FFMPEG"]=str(work/"absent-ffmpeg.exe")
        good=snapshot("#12AB45")
        feed(good)
        env["VALKYRIE_FRAME_DIR"]=str(work/"transaction")
        logs=work/"transaction.log"
        with logs.open("wb") as out:
            proc=subprocess.Popen([str(cli),"frames","8"],cwd=work,env=env,stdout=out,stderr=subprocess.STDOUT,
                                  creationflags=subprocess.CREATE_NO_WINDOW)
            try:
                until=time.monotonic()+5
                while time.monotonic()<until:
                    s=logs.read_text("utf-8",errors="replace")
                    if len(fingerprints(s))>=4: break
                    time.sleep(.1)
                else: raise AssertionError("good snapshot did not start")
                feed(snapshot("#FF2200",args.over_wide))
                assert proc.wait(timeout=15)==0
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        s=logs.read_text("utf-8")
        assert "FFmpeg" in s and "cannot start MP4 decoder" in s, s
        assert len(fingerprints(s))==32 and len(set(fingerprints(s)))==1, s
        print("PASS rejected unsupported video leaves the previously applied layout and all 32 frames unchanged")
if __name__=="__main__":
    main()

