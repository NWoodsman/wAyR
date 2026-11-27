# Draft: waypipe-server segfaults in NVIDIA driver during multithreaded dmabuf diff

Status: **draft, not filed.** Target: https://gitlab.freedesktop.org/mstoeckl/waypipe/-/issues
Local workaround in wAyR: run waypipe with `--video=h264`, `--no-gpu`, or `--threads 1`
(see `docs/DEV.md`).

---

**Title:** `server` segfaults in NVIDIA Vulkan driver in `start_copy_segments_from_dmabuf` while another worker frees a `VulkanBuffer` (dmabuf diff path, `--threads` > 1)

### Summary

With the default (multithreaded) dmabuf diff path, `waypipe server` crashes with SIGSEGV
after roughly 10–25 seconds of continuous dmabuf frames from an NVIDIA-rendered client. The
faulting thread is a work thread in `mainloop::dmabuf::start_copy_segments_from_dmabuf`,
inside `libnvidia-eglcore`. In both cores examined, another work thread is in the NVIDIA
driver at the same moment, dropping an `Arc<dmabuf::VulkanBuffer>` from a finished
`DiffDmabufTask2`.

With `--threads 1` the crash does not reproduce (45 s and 60 s runs). `--video=h264` and
`--no-gpu` are also stable. This suggests concurrent Vulkan use from several worker threads
that the NVIDIA driver doesn't tolerate: buffer/memory destruction on one thread while
another records or submits a copy, possibly on shared externally synchronized objects such
as a command pool or queue.

### Environment (server side, where the crash happens)

| | |
|---|---|
| waypipe | 0.11.3 (nixpkgs `2786a2a72088ecf32aea5b3ec52099e6a7cff78f`), features lz4/zstd/dmabuf/video |
| GPU | NVIDIA GeForce RTX 3050 OEM (PCI passthrough to a VM, 6 vCPUs) |
| Driver | NVIDIA 595.112.07, open kernel module; Vulkan API 1.4.329 |
| Kernel | Linux 6.18.62 (NixOS) |
| waypipe device log | `Timeline semaphore import/export: f; binary semaphore import: T` |
| Host compositor (client side) | weston 16.0.0 headless (repro); also wlroots-based compositor on a separate machine with RTX 3060 Ti / NVIDIA 595.104.02 / waypipe 0.11.3 |

The client side doesn't matter. It also reproduces with both waypipe ends on the same
machine and GPU.

### Reproduction (no remote machine needed)

```sh
# host compositor
weston --backend=headless --renderer=gl --shell=kiosk \
       --socket=wp-test --width=1280 --height=720 &

# waypipe client -> host
WAYLAND_DISPLAY=wp-test waypipe --socket "$XDG_RUNTIME_DIR/wp.sock" client &

# waypipe server running an NVIDIA EGL client at full size
waypipe --socket "$XDG_RUNTIME_DIR/wp.sock" server -- es2gears_wayland
```

- Default threads: `waypipe-server` dies with SIGSEGV after ~12–25 s (es2gears; 3 of 3 runs).
  The client app then gets `Broken pipe`.
- `--threads 1` on both ends: no crash in 45 s.
- `--video=h264` or `--no-gpu`: no crash in 30 s+.
- A small (300×300) es2gears window survived 40 s. The full 1280×720 window crashed. The
  original trigger was a compositor-in-a-window (wAyR) presenting 1280×720 XRGB8888 dmabufs
  with NVIDIA block-linear modifiers (`0x300000000606010`–`0x300000000606015`) and partial
  damage, which crashed in ~5–15 s.

### Backtraces

Faulting thread (`gdb` on the core, `info thread` / `bt`). Same in both cores:

```
* 1  Thread (LWP 53000)  in ?? () from libnvidia-eglcore.so.595.112.07
#0  ?? () from libnvidia-eglcore.so.595.112.07
#1  ?? () from libnvidia-eglcore.so.595.112.07
#2  ?? () from libnvidia-eglcore.so.595.112.07
#3  mainloop::dmabuf::start_copy_segments_from_dmabuf ()
#4  mainloop::work_thread ()
#5  std::sys::backtrace::__rust_begin_short_backtrace::<mainloop::main_interface_loop::{closure#1}::{closure#0}, ()> ()
#6  std::thread::lifecycle::spawn_unchecked<...>::{closure#1}
#7  std::sys::thread::unix::Thread::new::thread_start ()
#8  start_thread () from libc.so.6
#9  __clone3 () from libc.so.6
```

Concurrent work thread at crash time (from `coredumpctl info`), core 1:

```
#0  __futex_lock_pi64 (libc.so.6)
#1  __pthread_mutex_lock_full (libc.so.6)
#2  n/a (libnvidia-glsi.so.595.112.07 + 0x403c5)
#3  _nv004glsi (libnvidia-glsi.so.595.112.07 + 0x4c03e)
#4  n/a (libnvidia-eglcore.so.595.112.07 + 0x9e6261)
#5  n/a (libnvidia-eglcore.so.595.112.07 + 0xd48651)
#6  alloc::sync::Arc<mainloop::dmabuf::VulkanBuffer>::drop_slow
#7  core::ptr::drop_in_place<mainloop::DiffDmabufTask2>
#8  mainloop::work_thread
```

Core 2 (es2gears repro): the same `drop_slow` ← `drop_in_place<DiffDmabufTask2>` ←
`work_thread` path, that time inside an `ioctl` in `libnvidia-eglcore`.

### Notes / guesses

- The crash happens with ≥2 work threads and not with 1. The two threads are respectively
  recording/submitting a copy from a dmabuf-imported image, and destroying a staging
  `VulkanBuffer` (`vkDestroyBuffer`/`vkFreeMemory`). Vulkan requires external
  synchronization for some objects (command pools, queues, and the `VkDevice` for some
  operations). If these share a command pool or queue without a lock, that would explain it.
  NVIDIA's driver may be less forgiving here than Mesa.
- This device has no timeline semaphore import/export (`f`), so waypipe uses binary
  semaphores here. That code path may see less testing.
- Core dumps are available on request.
