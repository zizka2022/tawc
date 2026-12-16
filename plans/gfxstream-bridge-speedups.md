# gfxstream Bridge Speed-ups

Status 2026-12-16: **tier 1 is done** (Mesa patches 07 and 08, CI run
49814905824, commit 0ed740c). Results are under "Tier 1 results" below.
Tier 2 (zero-copy) is not started. The shell stays on the CPU renderer by
decision; the bridge is for apps that need the GPU.

Status 2026-12-15: research done, nothing built yet. The bridge works for the
Omarchy shell inside the nested Hyprland, but it costs about 3x the CPU of
Quickshell's CPU renderer. This plan ranks the ways to make it cheaper.

## Tier 1 Results (2026-12-16)

Measured headless (weston `--backend=headless`, wl_shm path), old driver
(d2d424e) vs new. Test programs: pocket-omarchy
`spikes/omarchy/tests/gfxstream/`.

| Test | Old | New |
|---|---|---|
| vkcube FIFO, fps | 634 (unthrottled) | 60 |
| vkcube, % of a core: vkcube / TAWC / weston | 76 / 36 / 12 | 7 / 8 / 8 |
| 23 ms GPU wait, guest CPU | 23 ms | 2.7 ms |
| Swapchain recreation + 3 frames, CPU | 5.4 ms | 3.5 ms |
| 600 recreations in a row | pass | pass, no fd leak |

What changed against the plan:

- **No per-image fences or deferred copies.** Qt renders on demand, so a
  copy deferred by one frame would leave the last frame of every change
  unshown. The present still waits once per frame, but only once; the
  second `QueueWaitIdle` was redundant.
- **The memory type was already right.** Patch 07 already picked
  coherent and cached memory for the readback.
- **The biggest win was not on the list.** FIFO pacing was broken: the old
  wait gave up after four immediate roundtrips, so FIFO apps ran
  unthrottled and woke the compositor four times a frame.
- **Removing those roundtrips exposed a bug.** They were also what read the
  Wayland socket, so an app without an event loop got no buffer releases
  and was eventually disconnected. The WSI now reads pending events
  itself.
- **Waits under 2 ms still spin.** `GFXSTREAM_BACKOFF_SPIN_US` (patch 08)
  lowers the spin limit, but 0.2-0.5 ms saved only about a quarter of the
  CPU and added up to 0.9 ms per wait, so the default stays at 2 ms. Fixing
  short waits needs a blocking wait (host-signalled), which is a larger
  gfxstream change.

In the nested Hyprland (2026-12-16 evening), same day, old vs new:

| Test | Old | New |
|---|---|---|
| vkcube, % of a core: vkcube / TAWC | 56-61 / 23-26 | 7 / 10 |
| Shell scale-flip 40, CPU: shell / TAWC | 10.8 s / 8.6 s | 7.2-7.6 s / 4.3-4.6 s |
| Shell window-soak 80, shell CPU | 15 s | 9-11 s |

Scale-flip 40 and window-soak 80 passed twice each on the new driver, with
no kills. Hyprland spends about 30% of a core showing a 60 fps 800x800
bridge window with either driver (1% at idle): the wl_shm upload, which is
tier 2's target.

Not yet tested: Firefox (needs Zink), and the AHB path (`tawc_gfxstream`),
which shares the pacing change.

## Where We Are

The shell (Qt Quick, Vulkan RHI) ran on the bridge from `/opt/gfxstream-test`
(guest ICD from CI, with d2d424e). These are short tests only, not a fix claim.

| Test | CPU renderer | Bridge |
|---|---|---|
| scale-flip 40, twice | pass | pass, shell and TAWC pids unchanged |
| window-soak 80, twice | pass | pass, shell and TAWC pids unchanged |
| Idle 60 s, shell / TAWC CPU | 0.05 s / 0.41 s | 0.03 s / 0.43 s |
| 10 scale flips, shell / TAWC CPU | 1.2 s / 0.3 s | 3.3 s / 1.9 s |
| window-soak 80, shell CPU | 4 s | 15 s |
| Frame time during flips, mean / p95 / max | 1.6 / 5 / 12 ms | 17 / 42 / 260 ms |

Frame time includes waits, so CPU time is the fairer measure.

vkcube over the bridge, near full screen (`bench-vkcube.sh`): about 270 fps
uncapped, with guest 2.1 ms and TAWC 1 ms of CPU per frame. That's about 5
context switches per frame, and window size barely changes it. Fixed per-frame
round trips dominate, not the pixel copy. At 60 fps that is about 18% of one
core.

The shell is costlier than vkcube because every scale flip or new window
resizes its surfaces. Each resize rebuilds the swapchain, which means new
images, a new readback buffer and new shm buffers, all through kumquat.

## How a Frame Is Presented Today

Patch 07 (`deps/mesa-patches/mesa/07-pocket-wsi-shm-fallback.patch`) is used
whenever the `tawc_gfxstream` global is absent, which is the case inside the
nested Hyprland:

1. `vkCmdCopyImageToBuffer` copies the image into the one readback buffer of
   the swapchain.
2. `gfxstream_vk_QueueWaitIdle` blocks until the host finishes.
3. The buffer is invalidated if its memory isn't coherent.
4. The pixels are copied with `memcpy` into a wl_shm slot. Hyprland offers
   ABGR8888, so there's no swizzle.
5. The surface is committed with full damage. Hyprland uploads the shm buffer
   to a GLES texture.

## Tier 1: Guest-Only Changes (No TAWC Install)

These are tested by unpacking the CI guest ICD to `/opt/gfxstream-test` and
pointing `VK_ICD_FILENAMES` at it, as was done for d2d424e.

### 1. Backport the busy-wait fix (Mesa patch 08). Do this first.

TAWC pins Mesa 25.3.6. Its `AddressSpaceStream::backoff()` calls
`sched_yield` in a loop and only starts sleeping after 50 million iterations.
Every synchronous host reply therefore spins a core until the host answers.
That includes patch 07's per-frame `QueueWaitIdle` and every allocation
during a swapchain rebuild.

Upstream fixed it in Mesa cae0e1618e0ca5d780fc289f5833446be08c9fb4
(2026-11-13). It spins for up to 2 ms, then sleeps between 50 and 250 µs, and
adds `resetBackoff()`. The change is about 56 lines in one file, so it should
apply to 25.3.6 with little or no fixing.

### 2. Rework the patch 07 present

- Give each swapchain image its own readback buffer and fence, and drop
  `QueueWaitIdle`. Mesa's own software WSI (`wsi_common_wayland.c`) already
  works this way. Optionally do the CPU copy one frame late, so the guest
  never waits for the GPU.
- Allocate readback memory from Adreno's memory type 6
  (HOST_VISIBLE | COHERENT | CACHED), so no invalidate is needed.
- Keep the readback and shm buffers across swapchain rebuilds when the size
  is unchanged, or when it shrinks. This targets the shell's resize cost
  directly.

### 3. Smaller items

- Use the readback dmabuf itself as the wl_shm pool fd, which drops the
  `memcpy`. A cached full-screen copy is only about 0.5 ms, and this brings
  coherency risk and needs an O_RDWR fd. Do it last, if at all.
- Damage: Hyprland already uploads only the damaged rects, but Qt's Vulkan
  RHI sends no present regions. Diffing frames to find damage would cost more
  than it saves.

### How to measure

- Run `bench-vkcube.sh` and record CPU ms and context switches per frame.
- Run the shell tests: scale-flip 40 and window-soak 80, with
  `QT_LOGGING_RULES=qt.scenegraph.time.*=true` for frame times.
- Compare against the table above.

The helper scripts were in this session's scratchpad and may be gone. They
are short to rewrite: read `/proc/<pid>/stat` ticks and
`/proc/<pid>/status` ctxt switches before and after a run.

## Tier 2: Zero-Copy (Needs One TAWC Install)

The swapchain images are already AHardwareBuffers on the TAWC side, and
Pocket's nested Hyprland already accepts `android_wlegl` buffers. The server
side is `spikes/omarchy/hyprland-android-wlegl.patch` in pocket-omarchy
(`src/protocols/AndroidWlegl.cpp`, `AHardwareBuffer_createFromHandle`), and
libhybris GLES clients use it today.

What's missing:

1. **TAWC hands the guest the full native handle of an image's AHB.** On
   Qualcomm that means both fds (buffer and metadata) and all the ints.
   `ahb_export.rs` already dlsyms `AHardwareBuffer_getNativeHandle`; today
   it only dups `data[0]`. Two ways to carry it:
   - a new request on the `tawc_gfxstream` protocol, on a side connection
     that the WSI opens to TAWC; or
   - a kumquat or cross-domain message, modelled on rutabaga 4f2bcaf
     `CrossDomainSendAhb`.
2. **The guest WSI sends that handle to Hyprland.** The sequence is
   `android_wlegl.create_handle(num_fds, ints)`, then `add_fd` once per fd,
   then `create_buffer(w, h, stride_in_pixels, format, usage, handle)`. Each
   image's wl_buffer is created once and reused.
3. **Sync.** android_wlegl has no fences. Before each commit, the WSI waits
   on a host sync_file (`vkGetSemaphoreFdKHR`) for the frame. Waydroid and
   libhybris handle this the same way.

This removes the GPU readback, the `memcpy` and Hyprland's texture upload.
It helps every Vulkan client in the nested desktop, and GL clients once Zink
rides the same WSI.

Pitfalls to check on the first frame:

- red/blue channel order;
- a vertical flip;
- UBWC-compressed buffers must be importable by Hyprland's blob GLES;
- `stride` is in pixels, not bytes;
- `usage` is 32-bit on the wire.

The note "imported AHB samples as zero" in
`gfxstream-bridge-remaining-work.md` was seen on the x86_64 AVD. On the
Adreno, TAWC already displays these AHBs correctly
(`test_vkcube_renders_via_ahb` passes).

Bundle this with the next planned TAWC install: d2d424e and the Mesa-Zink
assets (CI run 49559023041) need an install anyway.

## Tier 3: Later or Not Worth It

- **Newer Mesa and gfxstream.** Upstream has async command-buffer resets
  (Mesa d8cfbe82 with gfxstream 9d627f75) and dropped the global
  ResourceTracker mutex (Mesa 0c418c50). Both need the guest and host bumped
  together. Leave them for a version bump.
- **Host ring spin constants.** Retune only if profiling shows the host
  spinning after patch 08.
- **gfxstream host feature flags.** Upstream already forces the batching
  flags on (VulkanQueueSubmitWithCommands, VulkanBatchedDescriptorSetUpdate).
  There's nothing to gain here.
- **NEON or huge-page copy tricks.** glibc already picks the right `memcpy`
  for this CPU, and transparent huge pages are already on.

## Open Decisions

- **Shell renderer default.** Decided 2026-12-16: the shell stays on CPU.
  Its CPU renderer is cheap, and the bridge matters more for heavy apps
  (Firefox through Zink, games). Revisit after tier 1 and a long real-use
  soak, remembering that Turnip passed 160 windows and then died in real use.
- **Order.** The suggested order is tier 1, built and measured in one CI
  run, then tier 2 folded into the next TAWC install.
