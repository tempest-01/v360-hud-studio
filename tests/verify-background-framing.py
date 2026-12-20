#!/usr/bin/env python3
"""Windows acceptance of background framing without hardware or live app state."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from PIL import Image

def rgb(path):
    with Image.open(path) as source:
        return source.convert("RGB")

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ("product-dir","old-product","h264","wide","over-wide","ffmpeg"):
        p.add_argument("--"+key,type=Path,required=True)
    args=p.parse_args()
    with tempfile.TemporaryDirectory(prefix="hud-framing-") as folder:
        root=Path(folder)
        cli=root/"valkyrie-hud.exe"
        shutil.copy2(args.product_dir/cli.name,cli)
        shutil.copy2(args.old_product/cli.name,root/"old.exe")
        shutil.copytree(args.product_dir/"assets",root/"assets")
        conf=root/"config";conf.mkdir()
        ordinary={"id":"ordinary","type":"rect","x":225,"y":225,"width":30,"height":30,"color":"#121bff"}
        forbidden={"id":"ordinary-outside","type":"rect","x":0,"y":227,"width":16,"height":25,"color":"#fbff03"}
        background=Image.new("RGB",(120,40))
        for x,fill in [(0,(250,3,9)),(40,(19,194,48)),(80,(14,21,250))]:
            background.paste(fill,(x,0,x+40,40))
        background.save(conf/"stripes.png")
        for src,name in [(args.h264,"h264.mp4"),(args.wide,"wide.mp4"),(args.over_wide,"over-wide.mp4")]:
            shutil.copy2(src,conf/name)
        env = os.environ.copy()
        env["PATH"]=str(Path(env["WINDIR"])/"System32")
        for key in ("VALKYRIE_MANAGE_BRIDGE","VALKYRIE_SENSOR_SESSION"):
            env.pop(key,None)
        env["VALKYRIE_TELEMETRY"]=str(root/"absent-telemetry.json")
        env["VALKYRIE_FFMPEG"]=str(root/"absent-ffmpeg.exe")
        def view(z=100,x=0,y=0):return {"zoom":z,"panX":x,"panY":y}
        def capture(label,name,framing=None,*,binary=cli,external=False,loose=False,seconds=1):
            is_video=name.endswith(".mp4")
            media={"type":"video" if is_video else "image","path":name}
            if framing is not None:media["view"]=framing
            layout={"version":1,"mask":"circle","background":"#3f0817","backgroundMedia":media,"nodes":[ordinary,forbidden]}
            jsonc=json.dumps(layout)
            snap={"version":1,"jsonc":jsonc,"images":{},"videos":{}}
            snap["videos" if is_video else "images"][name]=(conf/name).read_bytes().hex()
            scene=conf/"applied-scene.json";scene.write_text(json.dumps(snap),encoding="utf-8")
            path=conf/"draft.jsonc";path.write_text(jsonc,encoding="utf-8")
            output=root/label
            params=[str(binary),"frames",str(seconds)]
            if loose:params+=["--config",str(path)]
            cfg={**env,"VALKYRIE_FRAME_DIR":str(output)}
            if external:cfg["VALKYRIE_FFMPEG"]=str(args.ffmpeg.resolve(strict=True))
            completed=subprocess.run(params,cwd=root,env=cfg,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,
                                     timeout=30,creationflags=subprocess.CREATE_NO_WINDOW)
            log=completed.stdout.decode("utf-8",errors="replace")
            assert completed.returncode==0,log
            frames=[rgb(file) for file in sorted(output.glob("frame-*.png"))]
            assert len(frames)==4*seconds,log
            return frames,log
        def assert_ring(image,color):
            for x,y in ((5,240),(474,240),(240,5),(240,474)):
                assert image.getpixel((x,y))==color,((x,y),image.getpixel((x,y)),color)
            for x,y in [(0,0),(0,479),(479,0),(479,479)]:
                assert image.getpixel((x,y))==(0,0,0)
            assert image.getpixel((240,240))==(18,27,255)
            assert all(image.getpixel((x,240))!= (251,255,3) for x in range(0,16))
        old,_=capture("old","stripes.png",binary=root/"old.exe")
        missing,_=capture("missing","stripes.png")
        reset,_=capture("reset","stripes.png",view())
        assert all(frame.tobytes()==old[0].tobytes() for frame in missing+reset)
        assert_ring(reset[0],(19,194,48))
        left,_=capture("left","stripes.png",view(160,-1000,1000))
        right,_=capture("right","stripes.png",view(300,1000,-1000))
        loose,_=capture("loose","stripes.png",view(160,-1000,1000),loose=True)
        assert_ring(left[0],(250,3,9));assert_ring(right[0],(14,21,250))
        assert all(frame.tobytes()==left[0].tobytes() for frame in loose)
        print("PASS PNG previous/default/reset RGB identical; opposite pan edges, no gaps, black corners, ordinary layers unchanged, loose and snap RGB identical")
        for name in ("h264.mp4","wide.mp4"):
            natural,nlog=capture(name+"-default",name,seconds=2)
            moved,mlog=capture(name+"-pan",name,view(170,-1000,1000),seconds=2)
            assert all("Media Foundation" in log and "external FFmpeg" not in log for log in (nlog,mlog))
            assert all(im.getpixel((0,0))==(0,0,0) and im.getpixel((240,240))==(18,27,255) for im in moved)
            assert all(any(im.getpixel(point)) and im.getpixel(point)!=(63,8,23) for im in moved for point in [(5,240),(474,240),(240,5),(240,474)])
            hs=lambda frames:{hashlib.sha256(im.tobytes()).hexdigest() for im in frames}
            assert hs(natural).isdisjoint(hs(moved)),(name,len(hs(moved)))
            # The wide clip's center-only moving marker can legitimately
            # fall outside a far-left crop. H.264 has moving texture inside it.
            assert len(hs(moved if name=="h264.mp4" else natural))>=2
            print(f"PASS Media Foundation {name}: {len(moved)} frames / {len(hs(moved))} variants, shifted full circle without uncovered edges")
        fallback,log=capture("external-pan","over-wide.mp4",view(180,1000,-1000),external=True)
        assert "external FFmpeg" in log,log
        assert all(image.getpixel((0,0))==(0,0,0) and image.getpixel((240,240))==(18,27,255) for image in fallback)
        assert all(image.getpixel(p)!=(63,8,23) and any(image.getpixel(p)) for image in fallback for p in [(5,240),(474,240),(240,5),(240,474)])
        print("PASS external FFmpeg beyond native-size policy, off-centre source crop fully covers the visible circle")
if __name__=="__main__":main()

