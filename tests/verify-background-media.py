#!/usr/bin/env python3
"""Exercise the packaged Windows CLI without hardware, with synthetic media only."""
import argparse, json, os, re, shutil, subprocess, tempfile, time
from pathlib import Path
from PIL import Image

def package_cli(origin, work):
    cli=work/"valkyrie-hud.exe"
    shutil.copy2(origin/cli.name,cli)
    shutil.copytree(origin/"assets",work/"assets")
    conf=work/"config";conf.mkdir()
    return cli,conf

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--product-dir",type=Path,required=True)
    p.add_argument("--h264",type=Path,required=True)
    p.add_argument("--over-wide",type=Path,required=True)
    p.add_argument("--ffmpeg",type=Path,required=True)
    a=p.parse_args()
    with tempfile.TemporaryDirectory(prefix="hud-bg-tests-") as tmp:
        work=Path(tmp); cli,conf=package_cli(a.product_dir,work)
        env=os.environ.copy()
        env["PATH"]=str(Path(env["WINDIR"])/"System32")
        env["VALKYRIE_TELEMETRY"]=str(work/"no-telemetry.json")
        env.pop("VALKYRIE_MANAGE_BRIDGE",None); env.pop("VALKYRIE_SENSOR_SESSION",None)
        env["VALKYRIE_FFMPEG"]=str(work/"absent-ffmpeg.exe")
        image=Image.new("RGB",(12,4),(19,194,48))
        for y in range(4):
            for x in range(4): image.putpixel((x,y),(250,3,9)); image.putpixel((x+8,y),(14,21,250))
        image.save(conf/"wide-green.png")
        Image.new("RGB",(12,4),(211,49,21)).save(conf/"replacement.png")
        for file,key in ((a.h264,"wall.mp4"),(a.over_wide,"huge.mp4")):
            shutil.copy2(file,conf/key)
        active=conf/"applied-scene.json"
        selected=conf/"loose.jsonc"
        foreground=[{"id":"ordinary","type":"rect","x":224,"y":226,"width":32,"height":32,"color":"#120AFF"},
                    {"id":"edge","type":"rect","x":0,"y":224,"width":16,"height":32,"color":"#ff0000"}]
        def layout(bg):
            return {"version":1,"mask":"circle","nodes":foreground,**({"backgroundMedia":bg} if bg else {})}
        def snap(bg, approved=True):
            imgs,videos={},{}
            if bg and approved:
                key=bg["path"];raw=(conf/key).read_bytes().hex()
                (imgs if bg["type"]=="image" else videos)[key]=raw
            return {"version":1,"jsonc":json.dumps(layout(bg)),"images":imgs,"videos":videos}
        def feed(bg,approved=True):
            path=conf/"new-snapshot.tmp"
            path.write_text(json.dumps(snap(bg,approved)),encoding="utf-8")
            os.replace(path,active)
        def capture(label, seconds=2, loose=False):
            out=work/label
            env["VALKYRIE_FRAME_DIR"]=str(out)
            args=[str(cli),"frames",str(seconds)]
            if loose:args+=["--config",str(selected)]
            result=subprocess.run(args,cwd=work,env=env,stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT,timeout=30,creationflags=subprocess.CREATE_NO_WINDOW)
            log=result.stdout.decode("utf-8",errors="replace")
            assert result.returncode==0,log
            frames=list(sorted(out.glob("frame-*.png")))
            assert len(frames)==seconds*4,log
            return frames,log
        bg={"type":"image","path":"wide-green.png"}
        feed(bg)
        frames,log=capture("applied-png")
        image=Image.open(frames[0])
        assert image.getpixel((240,240))==(18,10,255),"foreground paints over media"
        for pt in [(5,240),(240,5),(474,240),(240,474),(440,240)]:
            assert image.getpixel(pt)==(19,194,48),(pt,image.getpixel(pt))
        for pt in [(0,0),(0,479),(479,0),(479,479)]:
            assert image.getpixel(pt)==(0,0,0),(pt,image.getpixel(pt))
        colors=image.getcolors(maxcolors=4)
        assert colors is not None and len(colors)==3,"centered cover excludes both colored source side strips"
        selected.write_text(json.dumps(layout(bg)),encoding="utf-8")
        loose,_=capture("loose-png",loose=True)
        assert Image.open(loose[0]).tobytes()==image.tobytes(),"loose/preview-style media and applied pipeline agree"
        print("PASS PNG original aspect center crop, physical edge, all corners, safety ring and foreground; loose vs applied pixel match")
        feed({"type":"image","path":"replacement.png"})
        replaced,_=capture("replaced",1)
        assert Image.open(replaced[0]).getpixel((5,240))==(211,49,21)
        feed(None)
        cleared,_=capture("no-background",1)
        assert Image.open(cleared[0]).getpixel((5,240))==(0,0,0)
        assert Image.open(cleared[0]).getpixel((240,240))==(18,10,255)
        print("PASS background replacement and clearing restores legacy clipping")
        motion={"type":"video","path":"wall.mp4"}
        feed(motion)
        frames,log=capture("applied-mp4",4)
        assert "Media Foundation" in log and "external FFmpeg" not in log,log
        hashes=re.findall(r"frame_hash=([0-9a-f]+)",log)
        assert len(set(hashes))>=3,log
        im=Image.open(frames[0])
        assert im.getpixel((240,240))==(18,10,255)
        assert im.getpixel((0,0))==(0,0,0)
        assert any(any(Image.open(file).getpixel((x,7))) for file in frames for x in range(218,262)), "top ring must not be a black video letterbox"
        print(f"PASS real native H.264 animated full-circle background, {len(hashes)} frames/{len(set(hashes))} variants")
        dual=snap(motion)
        graph=json.loads(dual["jsonc"])
        graph["nodes"] += [{"id":"same-source-layer","type":"video","path":"wall.mp4","width":70,"height":70,"x":300,"y":160,"fit":"contain"}]
        dual["jsonc"]=json.dumps(graph)
        active.write_text(json.dumps(dual),encoding="utf-8")
        dual_frames,dual_log=capture("same-source-two-modes",2)
        assert dual_log.count("HUD video decoder: Media Foundation")==2,dual_log
        assert any(any(Image.open(file).getpixel((x,7))) for file in dual_frames for x in range(218,262))
        print("PASS same source serves normal layer and background with distinct crops and one archived asset")
        feed({"type":"video","path":"huge.mp4"})
        env["VALKYRIE_FFMPEG"]=str(a.ffmpeg.resolve(strict=True))
        frames,log=capture("external-crop",2)
        assert "HUD video decoder: external FFmpeg" in log,log
        assert any(Image.open(frames[0]).getpixel((240,7))),"FFmpeg cover must not leave black letterbox"
        print("PASS real external FFmpeg fallback with centered cover")
        env["VALKYRIE_FFMPEG"]=str(work/"absent-ffmpeg.exe")
        feed(bg)
        env["VALKYRIE_FRAME_DIR"]=str(work/"rejection")
        logpath=work/"rejection.log"
        with logpath.open("wb") as out:
            proc=subprocess.Popen([str(cli),"frames","7"],cwd=work,env=env,stdout=out,stderr=subprocess.STDOUT,creationflags=subprocess.CREATE_NO_WINDOW)
            try:
                end=time.monotonic()+4
                while time.monotonic()<end:
                    text=logpath.read_text("utf8",errors="replace")
                    if text.count("frame_hash=")>=4:break
                    time.sleep(.08)
                else:raise AssertionError("starting snapshot did not display")
                feed({"type":"video","path":"huge.mp4"})
                assert proc.wait(timeout=15)==0
            finally:
                if proc.poll() is None:proc.kill();proc.wait()
        text=logpath.read_text("utf8",errors="replace")
        hashes=re.findall(r"frame_hash=([0-9a-f]+)",text)
        assert "cannot start MP4 decoder" in text and len(hashes)==28 and len(set(hashes))==1,text
        print("PASS failed replacement keeps prior successful background and all 28 frames, without optional FFmpeg")

if __name__=="__main__":main()

