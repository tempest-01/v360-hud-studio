"""Synthetic gates. These are packaging tests, not legal or hardware sign-off."""
import importlib.util,io,unittest,zipfile
from pathlib import Path
spec=importlib.util.spec_from_file_location('pub',Path(__file__).resolve().parents[1]/'packaging/public-release.py')
P=importlib.util.module_from_spec(spec);spec.loader.exec_module(P)
class ReleaseTests(unittest.TestCase):
    def test_manifest_covers_bytes(self):
        buf=P.pack({'a':b'hi','b':b'123'},True)
        with zipfile.ZipFile(io.BytesIO(buf)) as z:
            m=P.A.manifest_entries(z,P.A.zip_entries(z),True);self.assertEqual(m['a'],P.H(b'hi'))
    def test_stale_license_rejected_vendor_mit_accepted(self):
        license=(P.ROOT/'LICENSE').read_bytes()
        good=lambda:io.BytesIO(P.pack({'LICENSE':license,'vendor/LICENSE':b'MIT License'}))
        bad=lambda:io.BytesIO(P.pack({'LICENSE':b'MIT License','vendor/LICENSE':license}))
        self.assertEqual(P.A.first_party(good(),good()),P.H(license))
        for a,b in [(good(),bad()),(bad(),good())]:
            with self.assertRaisesRegex(ValueError,'first-party'):P.A.first_party(a,b)
    def test_unexpected_runtime_rejected(self):
        source={'sensor-bridge/nuget-lock.json':b'{"packages":[]}',P.PINS:b''}
        for bad in ({'extra.exe':b'MZ'},{'runtime/extra.dll':b'dummy'}):
            with self.assertRaises(ValueError):P.pinned_runtime(source,bad)
    def test_pinned_hash_is_not_an_approval(self):
        data=b'alpha';s={P.PINS:(P.H(data)+'\tcomponent.dll').encode(),'sensor-bridge/nuget-lock.json':b'{"packages":[]}'}
        self.assertEqual(P.pins(s)['component.dll'],P.H(data))
        with self.assertRaises(ValueError):P.pinned_runtime(s,{P.BR+'component.dll':data})
    def test_unsafe_archive_name_rejected(self):
        with self.assertRaises(ValueError):P.pack({'../LICENSE':b'x'})
    def test_deterministic_pack(self):
        self.assertEqual(P.pack({'b':b'y','a':b'x'},True),P.pack({'a':b'x','b':b'y'},True))
if __name__=='__main__':unittest.main()
