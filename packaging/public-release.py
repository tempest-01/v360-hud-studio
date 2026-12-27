"""Build/check the public 0.5.0 trio. Never installs drivers, requests UAC, or publishes.
No existing local-review Windows ZIP is accepted as a build argument.
Run from a clean release commit; a fresh scratch directory is mandatory.
"""
import argparse, base64, datetime, hashlib, importlib.util, io, json, os, re, shutil
import subprocess, sys, tomllib, zipfile, gzip, zlib, tarfile
from pathlib import Path
from tempfile import TemporaryDirectory
ROOT = Path(__file__).resolve().parents[1]
def mod(n,p):
    spec=importlib.util.spec_from_file_location(n,p); m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m
A=mod('external',ROOT/'packaging/audit-external-media.py')
V='0.5.0'; BASE='V360-HUD-Studio-'+V
NAMES=tuple(BASE+'-'+s+'.zip' for s in ('Source-MITNC-1.1','Windows-x64-Portable','Third-Party-Sources-and-Notices'))
BR='runtime/sensor-review/'; H=lambda b:hashlib.sha256(b).hexdigest()
BRANDS={'editor-ui/studio-mark.png':'d78896a4634c141fa5cf57006e3dbc7328b722eb50fa58d23ba08afbd788d981','editor/icons/icon.ico':'784e13e5f9b952b41edc6234d498159a5677b135cf45cfb0a9e9fa16f890d5e6','editor/icons/tray.png':'45872819583f9f8267055bb64131da3746cd3f7707fe3bd0bf23156a0036f3f5'}
DB='compliance/notices/DiskInfoToolkit-databases.txt'
RAM='RAMSPDToolkit-NDD'; PINS='sensor-bridge/elevation-allowlist.tsv'
def need(v,s):
    if not v: raise ValueError(s)
def git(*args):return subprocess.check_output(['git',*args],cwd=ROOT)
def as_dict(z):return {k:z.read(i) for k,i in A.zip_entries(z).items()}
def unzip(b):
    with zipfile.ZipFile(io.BytesIO(b)) as z:return as_dict(z)
def pack(items, manifest=False):
    d=dict(items); d.pop('MANIFEST.tsv',None)
    if manifest:d['MANIFEST.tsv']=''.join('%s\t%d\t%s\n'%(n,len(b),H(b).upper()) for n,b in sorted(d.items())).encode()
    buf=io.BytesIO()
    with zipfile.ZipFile(buf,'w',zipfile.ZIP_DEFLATED,compresslevel=6) as z:
        for n,b in sorted(d.items()):
            i=zipfile.ZipInfo(A.normal_path(n),(2026,1,1,0,0,0));i.compress_type=zipfile.ZIP_DEFLATED;z.writestr(i,b)
    return buf.getvalue()
def commit_id(id):
    sha=git('rev-parse','--verify',id+'^{commit}').decode().strip();need(re.fullmatch('[0-9a-f]{40}',sha),'not a commit');return sha
def source_at(sha):
    s=unzip(git('archive','--format=zip',sha))
    need(all(n in A.SOURCE_TOP or n.split('/')[0] in A.SOURCE_ROOTS for n in s),'source root not reviewed')
    for n,b in s.items():
        need(not any(x.casefold() in A.PRIVATE for x in n.split('/')) and not n.lower().endswith(('.sys','.dll','.exe','.log','.pdb','.nupkg','.pfx','.key','.env')), 'non-source file: '+n)
        need(not any(H(b)==h for h in BRANDS.values()),'private brand in source')
    return s
def pins(s):
    result={}
    for line in s[PINS].decode().splitlines():
        h,n=line.split('\t');need(re.fullmatch(r'[0-9a-f]{64}',h) and '/' not in n and n not in result,'bad pin');result[n]=h
    return result
def pinned_runtime(s,p):
    lock=json.loads(s['sensor-bridge/nuget-lock.json'])['packages']
    expected={BR+Path(x['runtime_asset']).name:x for x in lock if x['role']=='runtime'}
    actual={n for n in p if n.lower().endswith('.dll')};need(actual==set(expected),'different DLL set')
    for n,x in expected.items():need(H(p[n])==x['runtime_sha256'].lower() and len(p[n])==x['runtime_size'],'locked DLL mismatch: '+n)
    for n,h in pins(s).items():need(H(p[BR+n])==h,'elevation pin mismatch: '+n)
    need({n for n in p if n.endswith('.exe')}=={'valkyrie-hud.exe','valkyrie-hud-editor.exe',BR+'valkyrie-sensor-bridge.exe'},'unexpected executable')
    return len(expected)
def trimmed_ram(c):
    path=next(n for n in c if n.startswith('compliance/source/'+RAM+'-'));rows=json.loads(c['compliance/provenance/UPSTREAM-SOURCE-LOCK.json'])
    row=next(x for x in rows if x['component']==RAM);need(H(c[path])==row['sha256'],'RAMSPD source input hash');files=unzip(c[path])
    project=next(v.decode('utf-8-sig') for n,v in files.items() if n.endswith('/RAMSPDToolkit/RAMSPDToolkit.csproj'))
    names=('SmbusI801','SmbusNCT6793','SmbusPIIX4')
    group=next(g for g in project.split('<ItemGroup ')[1:] if "Condition=\"'$(Configuration)' != 'Release_NDD'\">" in g).split('</ItemGroup>')[0]
    for name in names:need('EmbeddedResource Include="Resources\\'+name+'.gz"' in group,'NDD exclusion not established')
    remove=[n for n in files if '/RAMSPDToolkit/Resources/' in n and Path(n).stem in names and n.endswith(('.gz','.bin'))]
    need(len(remove)==6,'unexpected NDD exclusion set')
    for n in sorted(remove):
        b=files.pop(n);row['exclusions'].append(dict(path=n,sha256=H(b),size=len(b),reason='upstream non-NDD resource; not an input to the distributed binary'))
    c[path]=pack(files);row.update(sha256=H(c[path]),size=len(c[path]),members=len(files),modified_source_files=[])
    c['compliance/provenance/UPSTREAM-SOURCE-LOCK.json']=A.pretty(rows)
def matched_companion(s,p,c):
    rows=json.loads(c['compliance/provenance/UPSTREAM-SOURCE-LOCK.json'])
    for x in rows:
        if x.get('included'):need(H(c['compliance/source/'+x['file']])==x['sha256'].lower(),'source lock: '+x['component'])
    texts=json.loads(c['compliance/provenance/OFFICIAL-TEXT-LOCK.json'])
    for n,x in texts.items():need(H(c['compliance/notices/official/'+n])==x['sha256'].lower(),'upstream notice: '+n)
    r=json.loads(c['compliance/provenance/RUST-LOCKED-WINDOWS.json'])
    locked={}
    for n in ('Cargo.lock','editor/Cargo.lock'):
        for x in tomllib.loads(s[n].decode())['package']:
            if x.get('checksum'):locked[(x['name'],x['version'])]=x['checksum']
    for x in r['coverage']:
        need(locked.get((x['crate'],x['version']))==x['archive_sha256'],'Rust locked identity '+x['crate'])
        need(x['notices'] and all(c.get(n,'').strip() for n in x['notices']),'Rust notice '+x['crate'])
        if x['license_expression']=='MPL-2.0':
            need(H(c['compliance/source/rust/%s-%s.crate'%(x['crate'],x['version'])])==x['archive_sha256'],'MPL crate source')
    bd=unzip(c[A.BRIDGE_SOURCE]); need(H(c[A.BRIDGE_SOURCE])==json.loads(p[BR+'BUILD-PROOF.json'])['source_companion_sha256'].lower(),'bridge source mismatch')
    for n,b in bd.items():
        need(n in s and b.replace(b'\r\n',b'\n')==s[n].replace(b'\r\n',b'\n'),'bridge member '+n)
    need(bd.get('LICENSE')==s['LICENSE'],'bridge kit license missing')
    font=unzip(c[r['fontdue_source']]);need(font=={'fontdue-0.9.5-hud-patched/'+n[len('vendor/fontdue/'):]:b for n,b in s.items() if n.startswith('vendor/fontdue/')},'fontdue snapshot differs')
    provenance=json.loads(c['compliance/provenance/PAWNIO-RESOURCES-REVERIFIED.json'])
    lh=unzip(c[next(n for n in c if n.startswith('compliance/source/LibreHardwareMonitorLib-'))]); pawn=unzip(c[next(n for n in c if n.startswith('compliance/source/PawnIO.Modules-'))]);dll=p[BR+'LibreHardwareMonitorLib.dll']
    need(len(provenance['resources'])==12,'module count')
    for x in provenance['resources']:
        n=x['asset_name'];raw=next(b for f,b in lh.items() if f.endswith('/Resources/PawnIo/'+n))
        need(H(raw)==x['sha256'] and raw in dll and any(k.endswith('/'+Path(n).stem+'.p') for k in pawn),'module identity/source: '+n)
    rd=unzip(c[next(n for n in c if n.startswith('compliance/source/'+RAM+'-'))])
    need(not any(re.search(r'/Resources/(Binaries/)?(WinRing0|Smbus(I801|PIIX4|NCT6793))[^/]*\.(bin|gz|dll|sys)$',n,re.I) for n in rd),'unshipped NDD blobs included')
    disk=unzip(c[next(n for n in c if n.startswith('compliance/source/DiskInfoToolkit-'))])
    dd=p[BR+'DiskInfoToolkit.dll']; dblobs=[]
    for m in re.finditer(b'\x1f\x8b\x08',dd):
        try:dblobs.append(zlib.decompress(dd[m.start():],31).replace(b'\r\n',b'\n'))
        except zlib.error:pass
    for n in ('usb.ids','pci.ids'):
        need(next(b for k,b in disk.items() if k.endswith('/'+n)).replace(b'\r\n',b'\n') in dblobs,'disk ID dataset '+n)
    need(c.get(DB)==s['licenses/DISK-ID-DATABASES.txt'] and p.get('licenses/DISK-ID-DATABASES.txt')==c[DB],'database notice')
    return {'rust_notice_rows':len(r['coverage']),'embedded_pawnio_modules':12,'disk_id_datasets':2,'fontdue_files':len(font),'corresponding_source_archives':sum(x.get('included') is True for x in rows)}
def audit(directory,sha):
    src,prod,comp=(directory/n for n in NAMES)
    A.first_party(src,prod); A.verify(src); pm,_=A.verify(prod,require_manifest=True);cm,_=A.verify(comp,require_manifest=True);A.require_sources(cm)
    with zipfile.ZipFile(src) as z:s=as_dict(z)
    with zipfile.ZipFile(prod) as z:p=as_dict(z)
    with zipfile.ZipFile(comp) as z:c=as_dict(z)
    need(s==source_at(sha),'neutral source does not equal Git commit')
    need(A.product_runtime(pm)==json.loads(c[A.RUNTIME_LOCK]),'companion runtime IDs')
    need(not any(n.endswith(('DO-NOT-DISTRIBUTE.txt','LOCAL-REVIEW.md')) for n in p),'review-only product')
    proof=json.loads(p['PUBLIC-BUILD.json']);need(proof['source_commit']==sha and proof['product_version']==V and proof['source_zip_sha256']==A.digest_file(src),'build/source provenance')
    need(proof['brand_inputs']==BRANDS and all(p.get(n)==s[n] for n in ('LICENSE','LICENSING-SCOPE.md')),'source scope or brand mismatch')
    need(tomllib.loads(s['Cargo.toml'].decode())['package']['license-file']=='LICENSE' and tomllib.loads(s['editor/Cargo.toml'].decode())['package']['license-file']=='../LICENSE','Cargo license')
    need(all(tomllib.loads(s[n].decode())['package']['version']==V for n in ('Cargo.toml','editor/Cargo.toml')),'invalid version')
    need(p['licenses/DISTRIBUTION-0.5.0.md']==s['docs/DISTRIBUTION-0.5.0.md'] and c['DISTRIBUTION-0.5.0.md']==s['docs/DISTRIBUTION-0.5.0.md'],'distribution conditions')
    for n,b in p.items():
        if n.startswith('assets/'):need(s.get(n)==b,'mismatched runtime asset: '+n)
        if n.startswith('licenses/') and n in s:need(s[n]==b,'mismatched notice: '+n)
        if n.endswith(('.dll','.exe')):
            for v in (str(Path.home()),str(ROOT)):
                for path in (v,v.replace('\\','/')):
                    for enc in ('utf-8','utf-16le'):need(path.encode(enc).lower() not in b.lower(),'local account/source path in '+n)
    need(json.loads(p[BR+'BUILD-PROOF.json'])['profile']=='public-component-with-matching-source','bridge not qualified for public package')
    bridge_proof=json.loads(p[BR+'BUILD-PROOF.json'])
    entries={BR+x['path']:(x['bytes'],x['sha256'].lower()) for x in bridge_proof['inventory']}
    actual={n:(len(b),H(b)) for n,b in p.items() if n.startswith(BR) and n!=BR+'BUILD-PROOF.json'}
    need(entries==actual,'qualified bridge proof inventory does not match the bytes')
    need(not any(mark in p['README-portable.txt'].decode('utf-8-sig') for mark in ('仅供本机审阅','不能据此公开分发','????')),'stale or damaged public instructions')
    for x in ('https://github.com/tempest-01/v360-hud-studio/releases/tag/v0.5.0','Third-Party-Sources-and-Notices'):
        need(x.encode() in p['README-portable.txt'],'no directed source offer')
    facts=matched_companion(s,p,c)
    return dict(source_commit=sha, locked_runtime_dlls=pinned_runtime(s,p), build_profile=proof['profile'], product_entries=len(pm),companion_entries=len(cm),**facts,hashes={n:A.digest_file(directory/n) for n in NAMES})
def run(cmd,cwd=None,env=None):subprocess.run(cmd,cwd=cwd or ROOT,env=env,check=True)
def build(args):
    sha=commit_id('HEAD');need(not git('status','--porcelain'), 'use clean committed source')
    need(A.digest_file(args.prior)==A.PUBLIC_040_PIN,'unrecognized prior companion')
    work=args.scratch.resolve();out=args.output.resolve()
    need(not work.exists() and not out.exists() and work!=out and ROOT not in work.parents and work not in out.parents and out not in work.parents,'fresh independent paths required')
    s=source_at(sha);work.mkdir(parents=True);stage=work/'source';stage.mkdir()
    for n,b in s.items():
        f=stage/n;f.parent.mkdir(parents=True,exist_ok=True);f.write_bytes(b)
    run([sys.executable,'tools/generate-neutral-assets.py','--check'],stage)
    art={n:(args.brand_root/n).read_bytes() for n in BRANDS}
    need({n:H(b) for n,b in art.items()}==BRANDS,'not the reviewed brand overlay')
    page='editor-ui/index.html';mark='editor-ui/studio-mark.png';old=base64.b64encode(s[mark]);new=base64.b64encode(art[mark]);need(s[page].count(old)==1,'ambiguous overlay')
    for n,b in {**art,page:s[page].replace(old,new)}.items():(stage/n).write_bytes(b)
    env=os.environ.copy();env['PATH']=str(Path.home()/'.cargo/bin')+os.pathsep+env.get('PATH','');env['CARGO_NET_OFFLINE']='true';flags=[]
    for p,v in ((stage/'target','/_build'),(stage,'/_v360hud'),(Path.home()/'.cargo','/_cargo'),(Path.home()/'.rustup','/_rustup')):
        for path in (str(p),p.as_posix()):flags.append('--remap-path-prefix='+path+'='+v)
    env['CARGO_ENCODED_RUSTFLAGS']='\x1f'.join(flags)
    for manifest in ('Cargo.toml','editor/Cargo.toml'):
        # The real resolved Windows graph can be narrower than the inclusive source/notice set.
        tree=subprocess.check_output([str(Path.home()/'.cargo/bin/cargo.exe'),'tree','--offline','--locked','--features','portable,sensor-review','--target','x86_64-pc-windows-msvc','-e','normal,build','--prefix','none','--format','{p}','--manifest-path',manifest],cwd=stage,env=env).decode()
        with zipfile.ZipFile(args.prior) as pri: table=json.loads(pri.read('compliance/provenance/RUST-LOCKED-WINDOWS.json'))['coverage']
        registry={(r['crate'],r['version']) for r in table}
        for line in tree.splitlines():
            m=re.match(r'^([^ ]+) v([^ ]+)',line)
            if m and m[1] not in ('valkyrie-hud','valkyrie-hud-editor','fontdue'):need((m[1],m[2]) in registry,'missing selected Rust component: '+line)
    # The bootstrap candidate is compiled anew inside this run. Its deny markers are
    # first verified by the original tools. Never accept an external review ZIP.
    run(['powershell','-NoProfile','-File',str(stage/'packaging/build-portable.ps1'),'-OutputDirectory','target/pub-intermediate','-CargoTargetDirectory','target/cargo','-BridgePackageCache',str(args.nuget.resolve())],stage,env)
    boot=stage/'target/pub-intermediate';name='valkyrie-hud-'+V+'-sensor-review-local'
    review=boot/(name+'.zip');bs=boot/(name+'-sensor-sources.zip');carried=work/'carried.zip';A.rebuild(args.prior,review,bs,carried)
    p=unzip(review.read_bytes());c=unzip(carried.read_bytes())
    pinned_runtime(s,p)
    need(H(bs.read_bytes())==A.bridge_sha256(review),'source bootstrap')
    need('LOCAL REVIEW ONLY' in p[BR+'DO-NOT-DISTRIBUTE.txt'].decode('utf-8-sig'),'unrecognized bootstrap')
    # Create a new public kit with explicit origin rather than modifying the review artifact.
    p.pop(BR+'DO-NOT-DISTRIBUTE.txt');p.pop(BR+'LOCAL-REVIEW.md')
    p['README-portable.txt']=s['packaging/README-public-zh.txt'];p['licenses/THIRD-PARTY.md']=s['docs/DISTRIBUTION-0.5.0.md'];p['licenses/DISTRIBUTION-0.5.0.md']=s['docs/DISTRIBUTION-0.5.0.md']; p['licenses/DISK-ID-DATABASES.txt']=s['licenses/DISK-ID-DATABASES.txt']
    kit=unzip(bs.read_bytes());kit['LICENSE']=s['LICENSE'];kit['LICENSING-SCOPE.md']=s['LICENSING-SCOPE.md']; c[A.BRIDGE_SOURCE]=pack(kit)
    proof=json.loads(p[BR+'BUILD-PROOF.json']);proof['bootstrap_proof_sha256']=H(p[BR+'BUILD-PROOF.json']);proof['profile']='public-component-with-matching-source';proof['inventory']=[row for row in proof['inventory'] if BR+row['path'] in p];proof.pop('publicly_distributable');proof['source_companion_sha256']=H(c[A.BRIDGE_SOURCE]);p[BR+'BUILD-PROOF.json']=A.pretty(proof)
    r=json.loads(c['compliance/provenance/RUST-LOCKED-WINDOWS.json']); c[r['fontdue_source']]=pack({'fontdue-0.9.5-hud-patched/'+n[len('vendor/fontdue/'):]:b for n,b in s.items() if n.startswith('vendor/fontdue/')})
    trimmed_ram(c);c[DB]=s['licenses/DISK-ID-DATABASES.txt'];c['DISTRIBUTION-0.5.0.md']=s['docs/DISTRIBUTION-0.5.0.md']
    c['CORRESPONDING-SOURCE-REBUILD.md']+=b'\nFor 0.5.0 the privileged bridge checks the distributed runtime identities. The ordinary path does not grant elevation. For independently built versions see the source, lock, scripts and upstream module pipeline; no system policy change is part of this product. Non-NDD-only SMBus binaries were omitted from the RAMSPD source archive; none are compiled into the shipped NDD DLL.\n'
    out.mkdir(parents=True);(out/NAMES[0]).write_bytes(pack(s))
    p['PUBLIC-BUILD.json']=A.pretty({'profile':'locked-public-v1','product_version':V,'source_commit':sha,'source_zip_sha256':A.digest_file(out/NAMES[0]),'brand_inputs':BRANDS,'bootstrap_review_sha256':A.digest_file(review),'source_tree':'neutral Git tree except three pinned brand bytes and derived HTML data URI','compiler_flags_remap':'/_build /_v360hud /_cargo /_rustup','target':'x86_64-pc-windows-msvc','features':['portable','sensor-review']})
    (out/NAMES[1]).write_bytes(pack(p,True));(out/NAMES[2]).write_bytes(pack(c,True))
    report=audit(out,sha);(out/'SHA256SUMS.txt').write_text(''.join(h+'  '+n+'\n' for n,h in report['hashes'].items()),'ascii')
    return report
if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__); sub=ap.add_subparsers(dest='action',required=True)
    v=sub.add_parser('verify');v.add_argument('--commit',required=True);v.add_argument('--directory',type=Path,required=True)
    b=sub.add_parser('build')
    for k in ('scratch','output','prior','brand-root','nuget'):b.add_argument('--'+k,type=Path,required=True)
    args=ap.parse_args(); print(json.dumps(build(args) if args.action=='build' else audit(args.directory,commit_id(args.commit)),indent=2))
