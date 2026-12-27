"""Private release artifact audit and exact third-party companion carry-forward.

Python 3.11+. Opens archives read-only; never executes or extracts payloads.
This is not a license or publication gate.
"""
import argparse
import bz2
import gzip
import hashlib
import io
import json
import lzma
from pathlib import Path
import re
import tarfile
import zipfile

MEDIA_NAME = re.compile(
    r"(?i)(?:^|[_.-])(?:ffmpeg|ffprobe|ffplay)(?:[_.-]|$)"
    r"|^(?:lib)?(?:avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale|postproc)(?:[_.-]|$)"
    r"|^(?:lib)?zlib(?!(?:-rs)(?:[-.]|$))(?:[0-9_.-]|$)"
)
PRIVATE = {'data', '.git', 'target', 'dist'}
ZIP_MAGIC = (b'PK\x03\x04', b'PK\x05\x06')
MAX_ARCHIVE_MEMBER = 128 * 1024 * 1024
PIN = '83d5ec66181f26b88526eeda896fc6629939c877f2e2c40d6e27e8caa154546b'
PUBLIC_040_PIN = '09305f77924fd6837bb4abb64016f91e8cef9adfa6c1b7ca7959605c3a789bd5'
BRIDGE_PROOF = 'runtime/sensor-review/BUILD-PROOF.json'
BRIDGE_SOURCE = 'compliance/source/bridge-build/independent-sensor-source.zip'
RUNTIME_LOCK = 'compliance/provenance/MATCHING-PRODUCT-RUNTIME.json'
README = 'README-THIRD-PARTY.md'
SOURCE_ROOTS = {'assets', 'docs', 'editor', 'editor-ui', 'licenses', 'packaging',
                'sensor-bridge', 'src', 'tests', 'tools', 'vendor'}
SOURCE_TOP = {'.gitattributes', '.gitignore', 'build.cmd', 'Cargo.lock', 'Cargo.toml',
              'LICENSE', 'LICENSING-SCOPE.md', 'README.md'}
EXACT_OMIT = {
    'compliance/provenance/FFMPEG-ACTUAL-BINARY.json',
    'compliance/provenance/FFMPEG-TOOLCHAIN-NOTES.json',
    'compliance/provenance/MINGW-SOURCE.json',
    'compliance/source/valkyrie-hud-0.4.0-sensor-review-local-ffmpeg-sources.zip',
    'compliance/source/toolchain/MinGW-w64-14.0.0-upstream-source.zip',
}
OMIT_PREFIXES = ('compliance/notices/official/MinGW-w64-14.0.0/', 'compliance/notices/official/GCC-16.2.0/')
NEEDED = (
    'compliance/source/LibreHardwareMonitorLib-', 'compliance/source/PawnIO.Modules-',
    'compliance/source/DiskInfoToolkit-', 'compliance/source/BlackSharp.Core-', 'compliance/source/RAMSPDToolkit-NDD-',
    'compliance/source/rust/fontdue-', 'compliance/source/rust/cssparser-', 'compliance/source/rust/cssparser-macros-',
    'compliance/source/rust/dtoa-short-', 'compliance/source/rust/option-ext-', 'compliance/source/rust/selectors-',
    'compliance/notices/protocol/hogancv-', 'compliance/notices/protocol/itsmylife44-',
    'compliance/notices/rust/zlib-rs-', 'compliance/notices/official/webview2-',
)
COMPANION_TEXT = """# V360 HUD Studio · Third-party Corresponding Source and Notices

Keep this archive with the exact Windows x64 executable ZIP. It is not an
installer and is not a second product. No FFmpeg binary, FFmpeg build
material, or standalone zlib source from that prior media build is included.
Windows Media Foundation is supplied by Windows. Optional user-supplied
FFmpeg is obtained separately: https://ffmpeg.org/download.html#build-windows .

Preserved material includes LibreHardwareMonitor 0.9.6, DiskInfoToolkit
1.1.2, BlackSharp.Core 1.0.7, RAMSPDToolkit-NDD 1.4.2 (MPL-2.0), and the
matching upstream PawnIO.Modules 0.2.2 source for the 12 embedded resources
(LGPL-2.1-or-later). No separate driver installer is shipped. Five MPL Cargo
crates, the patched fontdue, the locked Rust/.NET notices (including the Rust
zlib-rs dependency and Zlib-license texts), and protocol attributions are
retained. The exact independent-bridge build source matching BUILD-PROOF is
nested here; its project source is also provided in the neutral MITNC-1.1 archive.

The product ships its WebView2 Loader / HIDAPI notices and attribution texts.
The full Microsoft WebView2 Evergreen Runtime, libusb-win32 system DLL/driver
and optional PawnIO driver are external prerequisites. Vendor trademarks and
production artwork retain their separate scope; no artwork is included here.

The manifest and provenance verify archive integrity, not codec-patent
clearance, public distribution authorization, or hardware acceptance.
"""

def digest_bytes(value):
    return hashlib.sha256(value).hexdigest()

def digest_file(value):
    with Path(value).open('rb') as data:
        return hashlib.file_digest(data, 'sha256').hexdigest()

def normal_path(name):
    name = name.replace('\\', '/').rstrip('/')
    parts = name.split('/')
    if not name or any(p in ('', '.', '..') or ':' in p for p in parts):
        raise ValueError(f'Invalid archive path: {name}')
    return name

def no_media_name(name, label):
    if any(MEDIA_NAME.search(part) for part in name.split('/')):
        raise ValueError(f'Bundled-media entry is prohibited: {label}!{name}')

def zip_entries(archive):
    result, seen = {}, set()
    for entry in archive.infolist():
        name = normal_path(entry.filename)
        folded = name.casefold()
        if folded in seen:
            raise ValueError(f'Duplicate archive name: {name}')
        seen.add(folded)
        if not entry.is_dir():
            result[name] = entry
    return result

def manifest_entries(archive, entries, required=False):
    if 'MANIFEST.tsv' not in entries:
        if required:
            raise ValueError('Missing required MANIFEST.tsv')
        return {}
    result = {}
    for row in archive.read(entries['MANIFEST.tsv']).decode('utf-8-sig').splitlines():
        name, length, digest = row.split('\t')
        name = normal_path(name)
        if (name == 'MANIFEST.tsv' or name not in entries or name in result
                or not re.fullmatch(r'[0-9a-fA-F]{64}', digest) or not length.isdecimal()):
            raise ValueError(f'Invalid manifest row for {name}')
        if entries[name].file_size != int(length):
            raise ValueError(f'Manifest length mismatch for {name}')
        with archive.open(entries[name]) as payload:
            if hashlib.file_digest(payload, 'sha256').hexdigest() != digest.lower():
                raise ValueError(f'Manifest digest mismatch for {name}')
        result[name] = digest.lower()
    if set(result) != entries.keys() - {'MANIFEST.tsv'}:
        raise ValueError('Manifest does not cover the exact archive')
    return result

def unpack_kind(name, head):
    lower = name.lower()
    if head.startswith(ZIP_MAGIC) or lower.endswith(('.zip', '.nupkg')):
        return 'zip'
    if lower.endswith(('.crate', '.tar', '.tar.gz', '.tgz', '.tar.xz', '.tar.bz2')):
        return 'tar'
    if lower.endswith(('.gz', '.xz', '.bz2')) or head.startswith((b'\x1f\x8b', b'\xfd7zXZ\x00', b'BZh')):
        return 'compressed'
    if lower.endswith(('.rar', '.7z', '.cab', '.zst')) or head.startswith((b'7z\xbc\xaf\x27\x1c', b'Rar!\x1a\x07')):
        raise ValueError(f'Unsupported opaque nested archive: {name}')
    return None

def nested_archive(raw, kind, label):
    if kind == 'zip':
        return zipfile.ZipFile(raw)
    if kind == 'tar':
        return tarfile.open(fileobj=raw, mode='r:*')
    # Some locked upstream source packages contain a lone compressed resource
    # (not an archive), for example RAMSPDToolkit's SmbusI801.gz.
    head = raw.read(8)
    raw.seek(0)
    reader = gzip.GzipFile if head.startswith(b'\x1f\x8b') else lzma.LZMAFile if head.startswith(b'\xfd7zXZ\x00') else bz2.BZ2File
    with reader(fileobj=raw) if reader is gzip.GzipFile else reader(raw) as decompressed:
        data = decompressed.read(MAX_ARCHIVE_MEMBER + 1)
    if len(data) > MAX_ARCHIVE_MEMBER:
        raise ValueError(f'Nested compressed resource exceeds audit limit: {label}')
    if data.startswith(ZIP_MAGIC):
        return zipfile.ZipFile(io.BytesIO(data))
    try:
        return tarfile.open(fileobj=io.BytesIO(data), mode='r:')
    except tarfile.ReadError:
        return None

def scan(archive, label, depth=0, verify_manifest=False):
    if depth > 5:
        raise ValueError(f'Archive nesting exceeds audit limit: {label}')
    if isinstance(archive, zipfile.ZipFile):
        entries = zip_entries(archive)
        # Entry names are always checked, including otherwise-empty directories.
        for item in archive.infolist():
            no_media_name(normal_path(item.filename), label)
        hashes = manifest_entries(archive, entries, verify_manifest)
        payloads = ((name, entry.file_size, archive.open(entry)) for name, entry in entries.items())
    else:
        hashes, payloads = {}, []
        for entry in archive:
            name = normal_path(entry.name)
            no_media_name(name, label)
            if entry.isfile():
                payloads.append((name, entry.size, archive.extractfile(entry)))
            elif not (entry.isdir() or entry.issym() or entry.islnk()):
                raise ValueError(f'Unsupported TAR member: {label}!{name}')
    count = 0
    for name, size, stream in payloads:
        with stream:
            head = stream.read(8)
            kind = unpack_kind(name, head)
            if kind:
                if size > MAX_ARCHIVE_MEMBER:
                    raise ValueError(f'Nested archive exceeds audit limit: {label}!{name}')
                with io.BytesIO(head + stream.read()) as raw:
                    nested = nested_archive(raw, kind, f'{label}!{name}')
                    if nested is not None:
                        with nested:
                            scan(nested, f'{label}!{name}', depth+1)
                        count += 1
    return hashes, count

def verify(path, *, require_manifest=False):
    # Save no files. Verify archive structure and manifest before reporting.
    with zipfile.ZipFile(path) as archive:
        hashes, count = scan(archive, str(path), verify_manifest=require_manifest)
    return hashes, count

def product_runtime(hashes):
    names = {name for name in hashes if name.startswith('runtime/') and name.lower().endswith(('.exe','.dll'))}
    names.update({'valkyrie-hud.exe', 'valkyrie-hud-editor.exe'})
    if 'runtime/sensor-review/valkyrie-sensor-bridge.exe' not in names:
        raise ValueError('Expected independent sensor bridge absent from product')
    return {name: hashes[name] for name in sorted(names)}

def bridge_sha256(product):
    with zipfile.ZipFile(product) as archive:
        proof = json.loads(archive.read(BRIDGE_PROOF))
    if proof['publicly_distributable'] is not False or proof['profile'] != 'local-review-only':
        raise ValueError('Independent sensor bridge review boundary unexpected')
    return proof['source_companion_sha256'].lower()

def check_dll_inventory(old, current):
    def dependencies(lock):
        return {k: v for k, v in lock.items() if k.lower().endswith('.dll')}
    if dependencies(old) != dependencies(current):
        raise ValueError('Runtime dependencies changed since 0.4.0; review matching sources')


def rebuild(prior, product, bridge_sources, output):
    predecessor = digest_file(prior)
    if predecessor not in (PIN, PUBLIC_040_PIN):
        raise ValueError('Third-party source input differs from reviewed predecessor')
    manifest, _ = verify(product, require_manifest=True)
    verify(bridge_sources)
    bridge_bytes = Path(bridge_sources).read_bytes()
    if digest_bytes(bridge_bytes) != bridge_sha256(product):
        raise ValueError('Independent bridge source does not match the product proof')
    with zipfile.ZipFile(prior) as archive:
        entries = zip_entries(archive)
        manifest_entries(archive, entries, required=True)
        if predecessor == PUBLIC_040_PIN:
            # This release already removed the old media payload. Retain only
            # the same third-party runtime set, replacing our own executables.
            require_sources(entries)
            old = json.loads(archive.read(RUNTIME_LOCK))
            current = product_runtime(manifest)
            check_dll_inventory(old, current)
        elif EXACT_OMIT - entries.keys():
            raise ValueError('Reviewed media-specific entries are missing from predecessor')
        ignored = EXACT_OMIT | {'MANIFEST.tsv', README, RUNTIME_LOCK}
        payload = {name: archive.read(entry) for name, entry in entries.items()
                   if name not in ignored and not name.startswith(OMIT_PREFIXES)}
    text_lock = 'compliance/provenance/OFFICIAL-TEXT-LOCK.json'
    prior_texts = json.loads(payload[text_lock])
    payload[text_lock] = pretty({name: proof for name, proof in prior_texts.items()
                                 if not name.startswith(('MinGW-w64-14.0.0/', 'GCC-16.2.0/'))})
    payload[RUNTIME_LOCK] = pretty(product_runtime(manifest))
    payload[README] = COMPANION_TEXT.encode('utf-8')
    payload[BRIDGE_SOURCE] = bridge_bytes
    require_sources(payload)
    with zipfile.ZipFile(output, 'x', zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
        for name, data in sorted(payload.items()):
            archive.writestr(name, data)
        archive.writestr('MANIFEST.tsv', ''.join(f'{name}\t{len(data)}\t{digest_bytes(data).upper()}\n'
                                                 for name, data in sorted(payload.items())))
    verify(output, require_manifest=True)

def require_sources(contents):
    for prefix in NEEDED:
        if not any(name.startswith(prefix) for name in contents):
            raise ValueError(f'Required non-media obligations absent: {prefix}')

def pretty(document):
    return (json.dumps(document, ensure_ascii=False, sort_keys=True, indent=2)+'\n').encode('utf-8')

def build_source(root, output):
    root = root.resolve()
    if not SOURCE_TOP.issubset({path.name for path in root.iterdir()}):
        raise ValueError('Expected clean source root does not exist')
    material = []
    for path in sorted(root.iterdir()):
        if path.name in SOURCE_TOP and path.is_file():
            material.append(path)
        if path.name not in SOURCE_ROOTS or not path.is_dir():
            continue
        for file in sorted(path.rglob('*')):
            parts = file.relative_to(root).parts
            if (not file.is_file() or any(part in PRIVATE | {'__pycache__'} for part in parts)
                    or parts[:2] == ('editor', 'gen')):
                continue
            if file.is_symlink() or file.suffix.casefold() in {'.exe','.dll','.sys','.nupkg','.pyc','.log'}:
                raise ValueError(f'Unexpected non-source file: {file.relative_to(root)}')
            no_media_name(file.relative_to(root).as_posix(), str(root))
            material.append(file)
    with zipfile.ZipFile(output, 'x', zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
        for file in material:
            archive.write(file, file.relative_to(root).as_posix())
    verify(output)

FIRST_PARTY_SHA = 'f54bfb72eac03311d12711c711bcf84d2652410e97e3e20462700fe4864ea6cb'

def first_party(source, product):
    """Exact first-party license only. Unrelated vendor MIT notices are legitimate."""
    for target in (source, product):
        with zipfile.ZipFile(target) as archive:
            entries = zip_entries(archive)
            if 'LICENSE' not in entries or digest_bytes(archive.read(entries['LICENSE'])) != FIRST_PARTY_SHA:
                raise ValueError(f'{target}: first-party LICENSE does not match the reviewed MITNC-1.1 bytes')
    return FIRST_PARTY_SHA

def trio(source, product, companion):
    first_party(source, product)
    verify(source)
    prod, p_n = verify(product, require_manifest=True)
    comp, c_n = verify(companion, require_manifest=True)
    require_sources(comp)
    if comp.get(BRIDGE_SOURCE) != bridge_sha256(product):
        raise ValueError('Product and source companion do not match the independent bridge')
    with zipfile.ZipFile(companion) as archive:
        if json.loads(archive.read(RUNTIME_LOCK)) != product_runtime(prod):
            raise ValueError('Companion runtime hashes do not match this product')
    with zipfile.ZipFile(source) as archive:
        names = set(zip_entries(archive))
        if not {'LICENSE', 'LICENSING-SCOPE.md', 'Cargo.lock', 'editor/Cargo.lock'}.issubset(names):
            raise ValueError('Expected clean, root-level MITNC-1.1 source layout absent')
        if any(name.split('/')[0] in PRIVATE or name.lower().endswith(('.exe','.dll','.nupkg','.sys'))
               for name in names):
            raise ValueError('Private/runtime entries present in MITNC-1.1 source')
    print(json.dumps({
       'no_bundled_ffmpeg': True,
       'windows_manifest_entries': len(prod),
       'companion_manifest_entries': len(comp),
       'companion_top_level_nested_archives_checked': c_n,
       'windows_nested_archives_checked': p_n,
       'exact_bridge_source_match': True,
       'public_release_ready': False,
    }, indent=2))

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    projects = parser.add_subparsers(dest='command', required=True)
    carry = projects.add_parser('rebuild-companion')
    for option in ('prior', 'product', 'bridge-sources', 'output'):
        carry.add_argument('--'+option, required=True, type=Path)
    final = projects.add_parser('audit')
    for option in ('source', 'product', 'companion'):
        final.add_argument('--'+option, required=True, type=Path)
    source = projects.add_parser('build-source')
    source.add_argument('--root', required=True, type=Path)
    source.add_argument('--output', required=True, type=Path)
    pair = projects.add_parser('first-party')
    pair.add_argument('source',type=Path); pair.add_argument('product',type=Path)
    inspect = projects.add_parser('inspect')
    inspect.add_argument('archive', type=Path)
    args = parser.parse_args()
    if args.command == 'first-party':
        print(first_party(args.source,args.product))
    elif args.command == 'rebuild-companion':
        rebuild(args.prior,args.product,args.bridge_sources,args.output)
    elif args.command == 'build-source':
        build_source(args.root,args.output)
    elif args.command == 'audit':
        trio(args.source,args.product,args.companion)
    else:
        verify(args.archive)
        print('Archive inspected without a bundled-media entry; public approval not assessed.')

if __name__ == '__main__':
    main()

