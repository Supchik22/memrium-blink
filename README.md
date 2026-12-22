<p align="center">
  <img src="icon.png" width="128" height="128" alt="Memrium Blink, light icon">
  &nbsp;&nbsp;
  <img src="icon-dark.png" width="128" height="128" alt="Memrium Blink, dark icon">
</p>

# Memrium Blink

A camera app: the picture goes straight to the graphics card, with hand-gesture reactions (MediaPipe hand models), background blur and studio light (a person-segmentation network), temporal noise reduction, picture improvement and FSR upscaling. The camera comes through the XDG camera portal and PipeWire, or V4L2 directly.

Part of the [Memrium desktop](https://github.com/Supchik22/memrium-desktop), built with the [chebrium](https://github.com/Supchik22/chebrium) toolkit. It builds on its own (`cargo build --release`) or with the whole desktop from memrium-desktop.

This repository is synced from the desktop's working tree; changes made here directly may be overwritten.

License: [GPL 3.0 or later](LICENSE).
