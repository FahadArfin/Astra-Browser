# GStreamer 1.26.11 D3D12 decoder-only benchmark build

Use a trusted local GStreamer 1.26.11 x64 MSVC SDK and runtime, a Git repository
containing the GStreamer 1.26.11 tag, PowerShell 7, and a Visual Studio x64 Native
Tools environment. The verified build used Windows SDK 10.0.26100.0 and MSVC
14.52.37032. Git and Windows `tar.exe` must be available to the build.

The script verifies tag 1.26.11 against commit
`e6ee9e63e033b9c8e343ba0bdfa7590ef81449ee`. It checks the SDK header and runtime
versions. Obtain SDK files from a source you trust. The build uses stock
`gstd3d12-1.0-0.dll` and stock codec libraries from those inputs.

The patch retains the upstream GStreamer copyright notices, including Seungha
Yang's 2023 notice in the registration unit. The generated source archive
includes GStreamer's `COPYING` file and the original files with their copyright
and LGPL notices. The extracted source includes the applied patch and the
generated adapter settings. The SDK helper added by the patch is LGPL-2.0-or-later.

## Build

From a Visual Studio x64 Native Tools prompt, start PowerShell 7. In this
directory, provide the source checkout, the combined SDK and runtime directory,
a new output directory, and the adapter's signed decimal DXGI LUID. Stock
`gst-inspect-1.0` shows the decoder's `adapter-luid` property. Adapter index
defaults to zero and uses GStreamer's D3D12 adapter enumeration.

```powershell
$parameters = @{
    SourceRepository = 'path-to-gstreamer-checkout'
    GStreamerSdk = 'path-to-trusted-gstreamer-sdk-and-runtime'
    OutputDirectory = 'new-benchmark-directory'
    AdapterIndex = 0
    AdapterLuid = [long](Read-Host 'DXGI adapter LUID in decimal')
}
./build.ps1 @parameters
```

The script extracts and patches sources in the new output directory, builds a
plugin with MSVC /O2, stages the SDK runtime DLLs and EXEs, and creates a
registry scoped to the staged runtime. It prints the resulting plugin hash and
verifies that `gst-inspect-1.0` lists exactly `d3d12h264dec` and `d3d12av1dec`.
The script requires an adapter that supports both codecs. Use the displayed
runtime directory as the benchmark runner's `--gst` argument. Supply
`--native-d3d12` for each run and compare with stock using the same LUID, clip
and pipeline. Verify EOS and the expected count of native NV12 D3D12 buffers
before comparing memory samples.

## Scope of the measurement

The registration unit creates one D3D12 device, checks its LUID, and registers
H.264 and AV1 decode. The build omits the optional D3D11 interop output,
other codecs, capture, and rendering elements. It compiles the original
decoder translation units using a small Windows SDK helper header in place of
the DirectX-Headers convenience types.

A stock-versus-candidate comparison measures those changes together. The build
uses the existing D3D12 support library, whose own device allocation and runtime
behavior still apply. The registry is specific to its path, host and graphics
setup. Rebuild in a new output directory if adapter IDs or SDK inputs change.
Reports from the headless native-output benchmark cover decode and texture
delivery. Product presentation and D3D11 texture interop require separate checks.
