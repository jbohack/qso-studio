QSO Studio for Windows
======================

Run the setup EXE to install QSO Studio for your Windows account. Start it from the Start menu
or choose the optional desktop shortcut during setup. With the portable ZIP, extract it and
run "QSO Studio.exe" directly. The app opens in its own window using Microsoft Edge WebView2.

Close QSO Studio before updating or uninstalling it. To uninstall, open Windows Settings >
Apps and select QSO Studio. Uninstalling preserves settings, logs and other station data in
%APPDATA%\QSO Studio or the folder configured through QSO_STUDIO_DATA.

Before the first run:
- Radio: install the radio's USB driver (Yaesu and many others: the Silicon Labs CP210x driver;
  Icom: its own USB driver). In Settings > Radio pick the radio type (Yaesu, Kenwood, Icom,
  FT-817 family, or any radio WSJT-X knows through Hamlib), its COM port, and the baud rate set
  in the radio's menu. A Yaesu shows two COM ports: the "Enhanced" one is CAT.
- Audio: pick the radio's "USB Audio CODEC" input and output in Settings > Audio. Don't let
  Windows use it for system sounds (Settings > System > Sound): they would go out on the air.
- Clock: FT8 needs your clock within about a second. Windows' own time sync is often too coarse;
  a tool such as Meinberg NTP or Dimension 4 keeps it right.
- For phone or tablet access, turn on Settings > Web page > Web page on the local network.
  Open the address shown there on your device. If Windows Firewall prompts you, allow access on
  Private networks only. Anyone on that network can use the controls while access is enabled.

WSJT-X: if it's installed, QSO Studio uses its decoder (jt9) and reads its settings and log. Don't
run both at once with the radio connected: only one program can own the radio's port.

License: QSO Studio is free software under the GNU General Public License, version 3 or later
(LICENSE.txt), with no warranty. ft8_lib (LICENSE-ft8_lib.txt), Leaflet (LICENSE-leaflet.txt)
and TrustedQSL's configuration (LICENSE-tqsl.txt) keep their own licenses. Notices for
WSJT-X, JS8Call, KISS FFT and the Rust libraries are in THIRD-PARTY-LICENSES.txt.
Source code: https://github.com/jbohack/qso-studio
