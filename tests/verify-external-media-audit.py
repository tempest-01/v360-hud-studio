"""Device-free regression for recursive packaging and manifest checks."""
import hashlib
import importlib.util
import io
from pathlib import Path
import tarfile
import unittest
import zipfile

source = Path(__file__).resolve().parents[1] / 'packaging' / 'audit-external-media.py'
spec = importlib.util.spec_from_file_location('media_audit', source)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

def zip_bytes(items, manifest=False):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, 'w') as archive:
        for path, raw in items.items():
            archive.writestr(path, raw)
        if manifest:
            archive.writestr('MANIFEST.tsv', ''.join(
                f'{name}\t{len(data)}\t{hashlib.sha256(data).hexdigest().upper()}\n'
                for name, data in items.items()))
    buffer.seek(0)
    return buffer

class ArchiveChecks(unittest.TestCase):
    def test_first_party_is_exact_without_rejecting_vendor_mit(self):
        root_license = (source.parents[1] / 'LICENSE').read_bytes()
        good = zip_bytes({'LICENSE': root_license,'licenses/vendor/MIT':b'MIT License'})
        self.assertEqual(gate.first_party(good,good),gate.FIRST_PARTY_SHA)
        for data in (b'MIT License',root_license+b' '):
            stale=zip_bytes({'LICENSE':data,'licenses/vendor/mitnc':root_license})
            with self.assertRaisesRegex(ValueError,'first-party'):
                gate.first_party(good,stale)
            with self.assertRaisesRegex(ValueError,'first-party'):
                gate.first_party(stale,good)

    def test_no_runtime_false_positive_for_actual_zlib_rs_license(self):
        with zipfile.ZipFile(zip_bytes({
                'compliance/notices/rust/zlib-rs-0.6.9/LICENSE': b'notice',
                'compliance/notices/rust/bytemuck/LICENSE-ZLIB': b'notice',
        }, manifest=True)) as archive:
            result, count = gate.scan(archive, 'with-manifest', verify_manifest=True)
            self.assertEqual(len(result), 2)
            self.assertEqual(count, 0)

    def test_reject_bundled_binary_in_nested_member_even_with_valid_manifest(self):
        inner = zip_bytes({'nested/runtime/FFmpeg.EXE': b'fixture'}).getvalue()
        with zipfile.ZipFile(zip_bytes({'arbitrary-name.dat': inner}, manifest=True)) as archive:
            with self.assertRaisesRegex(ValueError, 'Bundled-media entry'):
                gate.scan(archive, 'renamed-nested-zip')

    def test_reject_nested_old_source_inside_tar(self):
        compressed = io.BytesIO()
        with tarfile.open(fileobj=compressed, mode='w:gz') as archive:
            entry = tarfile.TarInfo('data/zlib-1.4.tar.xz')
            entry.size = len(b'fixture')
            archive.addfile(entry, io.BytesIO(b'fixture'))
        with zipfile.ZipFile(zip_bytes({'ordinary.crate': compressed.getvalue()})) as archive:
            with self.assertRaisesRegex(ValueError, 'Bundled-media entry'):
                gate.scan(archive, 'nested-tar')

    def test_prior_dll_inventory_is_exact(self):
        old = {'bridge.exe': 'v1', 'dep.dll': 'locked'}
        gate.check_dll_inventory(old, {'bridge.exe': 'v2', 'dep.dll': 'locked'})
        for current in ({}, {'dep.dll': 'changed'}, {**old, 'extra.DLL': 'new'}):
            with self.assertRaisesRegex(ValueError, 'Runtime dependencies changed'):
                gate.check_dll_inventory(old, current)

    def test_detect_unmanifested_payload(self):
        buffer = zip_bytes({'notice.txt': b'notice'}, manifest=True)
        with zipfile.ZipFile(buffer, 'a') as archive:
            archive.writestr('extra.txt', b'not in manifest')
        with zipfile.ZipFile(buffer) as archive:
            with self.assertRaisesRegex(ValueError, 'Manifest does not cover'):
                gate.scan(archive, 'fake-manifest')

if __name__ == '__main__':
    unittest.main()

