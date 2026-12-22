#!/usr/bin/python3
"""Make target/bundled/PV Synth.component (the AU) from the CLAP that
`cargo xtask bundle pvsynth --release` (or bundle-universal) built.

    cargo xtask bundle pvsynth --release && scripts/bundle-au.py

The same library carries the AUv2 entry point (clap-wrapper, see src/lib.rs),
so the CLAP's binary, universal or not, is the AU's. Does not install. Signed
ad hoc, like the VST3 and CLAP. pv-synth#24.
"""
import pathlib, plistlib, re, shutil, subprocess

root = pathlib.Path(__file__).resolve().parent.parent
version = re.search(r'^version = "(.*)"', (root / 'Cargo.toml').read_text(), re.M).group(1)
lib = root / 'target' / 'bundled' / 'PV Synth.clap' / 'Contents' / 'MacOS' / 'PV Synth'
out = root / 'target' / 'bundled' / 'PV Synth.component'

shutil.rmtree(out, ignore_errors=True)
(out / 'Contents' / 'MacOS').mkdir(parents=True)
# The VST3 and CLAP are this same library, so they carry the AU's window class too. macOS keeps one class
# of each name per app: with the VST3 loaded first, the host found that one, not ours, and the AU had no
# window. So the AU's copy gets a name of its own, of the same length.
code = lib.read_bytes()
shared, own = b'wrapAsAUV2_cocoaUI_', b'wrapInAUV2_cocoaUI_'
assert len(shared) == len(own) and code.count(shared), 'the AU window class is not where it was: see vendor/clap-wrapper/build.rs'
binary = out / 'Contents' / 'MacOS' / 'PV Synth'
shutil.copy2(lib, binary)
binary.write_bytes(code.replace(shared, own))
major, minor, patch = (int(n) for n in version.split('.'))
info = dict(
    CFBundleDevelopmentRegion='English', CFBundleIdentifier='com.spacekidlabs.pvsynth.component',
    CFBundleName='PV Synth', CFBundleDisplayName='PV Synth', CFBundleExecutable='PV Synth',
    CFBundlePackageType='BNDL', CFBundleShortVersionString=version, CFBundleVersion=version,
    NSHighResolutionCapable=True, LSMinimumSystemVersion='11.0',
    AudioComponents=[dict(
        name='SpaceKidLabs: PV Synth', description='Real-time phase vocoder synthesizer',
        factoryFunction='GetPluginFactoryAUV2', type='aumu', subtype='PvSy', manufacturer='SpKL',
        version=major * 65536 + minor * 256 + patch, sandboxSafe=True)],
)
with (out / 'Contents' / 'Info.plist').open('wb') as f:
    plistlib.dump(info, f)
(out / 'Contents' / 'PkgInfo').write_text('BNDL????')
subprocess.run(['codesign', '--force', '--sign', '-', str(out)], check=True)
print(f'Created an AU bundle at {out}')
