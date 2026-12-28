# Virtual camera setup on Arch Linux

PhantomCam writes to a `v4l2loopback` device. These commands need root and are
never run by the application. Update the system first (`sudo pacman -Syu`) if the
package databases are out of date, to avoid a partial upgrade.

```sh
# Use the headers matching your kernel: linux-headers, linux-lts-headers, linux-zen-headers.
sudo pacman -S --needed linux-lts-headers v4l2loopback-dkms v4l2loopback-utils
sudo modprobe v4l2loopback devices=1 video_nr=20 card_label="PhantomCam" exclusive_caps=1
```

This builds a kernel module and adds `/dev/video20` until the next reboot. With
Secure Boot on, the module must be signed or it will not load.

Check it, then start PhantomCam *before* opening the call app, because with
`exclusive_caps=1` the device only looks like a camera while something writes to it:

```sh
phantomcam doctor
phantomcam output-test --device /dev/video20    # generated colour bars
phantomcam passthrough --device /dev/video20    # your live camera
phantomcam app --device /dev/video20            # the app, broadcasting
```

## Undo

```sh
sudo modprobe -r v4l2loopback      # close apps using the device first
sudo pacman -Rs v4l2loopback-dkms v4l2loopback-utils
```
