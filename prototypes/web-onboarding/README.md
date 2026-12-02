# Texas Instruments Out of Box Installer web interface

## On the board

Open the board’s Ethernet IP address in your browser. As soon as Ethernet has an IPv4 address, the installer uses that connection and opens the OS catalog. Plugging a cable into a board during Wi-Fi onboarding also opens the catalog.

Without Ethernet, join the board’s open setup network (for example, `TMDS62LEVM-TOBI-AP`) and open the captive portal or the HTTP address on the board console. Connect the board to your Wi-Fi network. On a radio that can host the AP while connecting, the portal shows the new LAN address. On a single-role radio, read the address on the board console and reopen the installer on that LAN.

If the board cannot reach the catalog, open **Proxy settings** and choose **Texas Instruments proxy**, **Manual proxy**, or **Board default**. **Save and retry catalog** applies the choice to catalog requests and image downloads for this installer session.

Select an image for the detected board and a storage device. Review the device name, path and erase confirmation before starting. The board downloads and writes the image, verifies it and reports progress to the browser. You can reopen the page to follow an installation in progress. Writing to the MicroSD card used to boot TOBI replaces the installer on that card.

## Local development

To exercise the interface on a workstation, serve its files from the repository root.

```sh
python3 -m http.server 8080 --bind 127.0.0.1 --directory prototypes/web-onboarding
```

The [local wired example](http://127.0.0.1:8080/) opens the catalog. The [local AP example](http://127.0.0.1:8080/?via=ap) starts with wireless setup. Both use sample images and storage. The sample secured network is **Lab network** with password `boarddemo`.

[Asset credits](assets/ASSET-SOURCES.md)
