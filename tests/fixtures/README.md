# Original browser video fixture

`browser-video.webm` is an original 320 × 180 VP8 test video, generated locally
with Chromium Canvas.captureStream and MediaRecorder. It alternates IDMXL's
green background and draws the words “IDMXL generated test”. It contains no
downloaded media, personal information, audio or third-party footage.

The encoded fixture is retained to make browser playback tests independent of
headless graphics/encoder timing. The product's media engine is exercised
separately with the generated audio/video/manifest fixtures in `test_media.py`.
This file is test data and is not part of the application's installer resources.
