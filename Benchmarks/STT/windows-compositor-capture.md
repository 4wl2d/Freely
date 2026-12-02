# Record Windows compositor timing

Use a native Windows 11 QA client and an explicitly selected disposable display that shows only the synthetic replay. Move unrelated windows and notifications off that display before recording. Run the recorder and playback controls on a different display so they stay outside the reviewed crop. The recorder captures a fixed physical-pixel region of one selected display, retains the Windows capture indicator and uses video only.

Build the standalone QA tool from the candidate checkout. The installed Freely package and its normal launch route stay separate.

```powershell
kb run project-cargo -- cargo-build --locked --release -p freely-desktop --bin windows_compositor_capture
./target/release/windows_compositor_capture.exe --list-displays
./target/release/windows_compositor_capture.exe --record-qa-disposable-display '\\.\DISPLAY2' 1920 1080 100 100 520 160 12
```

Compare the listed desktop bounds with the arrangement in Windows Display Settings, then copy the GDI name of the disposable display on that side of the desktop. After the device name, pass the display's physical width and height, then the crop's x, y, width and height from its upper-left corner, then the duration in seconds. Choose a crop that includes all text used for the latency check. Start the fixture only after the recorder reports that the capture is running. Record the actual question or word end on the Windows QPC clock in the independent playback instrumentation.

The recorder accepts runs of up to 20 seconds, 2,000 unique timestamps and 512 MiB of retained frame data. It checks the selected display identity and resolution throughout capture. It writes after capture and uses a new user-only directory under LocalAppData on a fixed local volume with persistent access controls. It rejects redirected profile folders before capture. A completed `capture.json` records the crop, frame indexes, compositor QPC timestamps in nanoseconds and SHA-256 of `frames.bgra`. That file contains the actual tightly packed, top-down BGRA pixels for all retained frames. Keep the bundle and trace files in private QA evidence storage. [Windows volume access-control flags](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationw)

Windows Graphics Capture reports the QPC time at which the compositor rendered each frame as a TimeSpan. The recorder converts 100 ns ticks to ns on the same host clock as the GPUI scene trace. Review adjacent frames around each measured transition. A missing frame interval bounds the observed transition rather than locating it exactly. Repeat the measurement if a gap prevents establishing the required latency or if the replay outlasts the recorded interval. [Monitor selection API](https://learn.microsoft.com/en-us/windows/win32/api/windows.graphics.capture.interop/nf-windows-graphics-capture-interop-igraphicscaptureiteminterop-createformonitor) · [Compositor frame clock](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.direct3d11captureframe.systemrelativetime?view=winrt-26100)

To inspect a frame by index, run from the private bundle directory. This example extracts frame 123 to a new PPM without resampling or inventing frame times.

```powershell
@'
import json
import sys
from pathlib import Path

index = int(sys.argv[1])
receipt = json.loads(Path("capture.json").read_text(encoding="utf-8"))
width, height = (receipt["region"][key] for key in ("width", "height"))
assert 0 <= index < len(receipt["frames"])
assert receipt["frames"][index]["index"] == index
size = width * height * 4
with Path(receipt["capture"]["path"]).open("rb") as stream:
    stream.seek(index * size)
    bgra = stream.read(size)
assert len(bgra) == size
rgb = bytearray(width * height * 3)
rgb[::3], rgb[1::3], rgb[2::3] = bgra[2::4], bgra[1::4], bgra[0::4]
with Path(f"frame-{index}.ppm").open("xb") as out:
    out.write(f"P6\n{width} {height}\n255\n".encode() + rgb)
print(receipt["frames"][index]["displayHostNs"])
'@ | python - 123
```

Use the inspected frame indexes and bound recorder artifact in the visibility evidence. Mark text that stays occluded, cropped, incorrect or absent as unverified. The recording is a compositor observation on the Windows QA host. Verify participant-side visibility separately with the intended meeting client.
