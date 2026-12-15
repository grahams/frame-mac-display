# Vendored camera code

`xrcams.c/h` and `tp.c/h` are copied unchanged from Frametop
(https://github.com/Frametop/frametop, `hands/camd/`, commit 211173a7ea2436c9f3d4f56c078eb13bbebdaec4), MIT License,
Copyright (c) 2026 DeeJanuz (`LICENSE.Frametop`). `xrcams` is itself adapted from
FrameEyeCameraFeed, MIT License, Copyright (c) 2026 Curtis English
(`LICENSE.FrameEyeCameraFeed`).

They find the cameras SteamVR's XRService runs and the buffers it fills (`xrcams`), and read the
kernel's `v4l2:v4l2_dqbuf` tracepoint, which says which buffer has just been filled (`tp`). They
only read: the topology and format ioctls, `/proc`, and the tracepoint.
