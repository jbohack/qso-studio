QSO Studio for Windows
======================

Run "QSO Studio.exe". It opens in its own window (Microsoft Edge WebView2, built into Windows 10
and 11) and is also on your network at http://<this PC>:8075 for a phone or tablet.

Before the first run:
- Radio: install the radio's USB driver (Yaesu and many others: the Silicon Labs CP210x driver;
  Icom: its own USB driver). In Settings > Radio pick the radio type (Yaesu, Kenwood, Icom,
  FT-817 family, or any radio WSJT-X knows through Hamlib), its COM port, and the baud rate set
  in the radio's menu. A Yaesu shows two COM ports: the "Enhanced" one is CAT.
- Audio: pick the radio's "USB Audio CODEC" input and output in Settings > Audio. Don't let
  Windows use it for system sounds (Settings > System > Sound): they would go out on the air.
- Clock: FT8 needs your clock within about a second. Windows' own time sync is often too coarse;
  a tool such as Meinberg NTP or Dimension 4 keeps it right.
- Windows Firewall asks once whether QSO Studio may use the network: allow Private networks if you
  want the phone page.

WSJT-X: if it's installed, QSO Studio uses its decoder (jt9) and reads its settings and log. Don't
run both at once with the radio connected: only one program can own the radio's port.

License: QSO Studio is free software under the GNU General Public License, version 3 or later
(LICENSE.txt), with no warranty. ft8_lib (LICENSE-ft8_lib.txt) and Leaflet (LICENSE-leaflet.txt)
keep their own licenses.
