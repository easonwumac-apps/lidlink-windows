# Changelog

What changed in each version of Lidlink for Windows, newest first. 每一版的英文說明之後附有中文。

## 0.1.11 - 2026-12-28

Your PC can stay unlocked while you use it from the phone.

### Added

- **Don't lock automatically while connected** in the tray menu, off at first. The screen already stayed on while a phone showed it; with this on, the screen saver and the automatic lock wait too. Anyone at the PC can use it in the meantime. Locking it yourself still works.

### 中文

用手機操作時，電腦可以不要自己鎖定。

- **新功能**：系統匣選單多了「連線時不要自動鎖定」，預設關閉。手機顯示畫面時，螢幕本來就會保持開著；打開這個開關後，螢幕保護程式和自動鎖定也會等你用完。這段時間，電腦旁邊的人也能使用它。你仍然可以自己鎖定。

## 0.1.10 - 2026-12-28

A better chance of a direct picture when you are away from home.

### Fixed

- Some public and office networks shut the way to your PC when its packets came before your device's own. Away from home, the PC now lets your device go first, so the picture can come straight to it more often.

### 中文

出門在外時，畫面更有機會直接連到你的電腦。

- **修正**：有些公共或公司網路，會因為電腦的封包比你的裝置先到而擋掉連線。現在出門在外時，電腦會讓你的裝置先送，畫面就更有機會直接連上。

## 0.1.9 - 2026-12-27

Scan the pairing code with the phone's own camera, and a sharper picture on your own network.

### Changed

- The pairing code now opens Lidlink straight from the iPhone's Camera. If Lidlink is not on the phone yet, the page it opens leads to the App Store.

### Fixed

- The picture no longer loses quality while the screen stands still. On Wi-Fi a resting phone was taken for a slow network.

### 中文

現在可以直接用手機相機掃描配對 QR 碼，在自己的網路上畫面也更清楚。

- **調整**：用 iPhone 的相機掃描配對 QR 碼，就會直接打開 Lidlink。手機還沒安裝時，會打開帶你到 App Store 的網頁。
- **修正**：畫面靜止時不再變模糊。先前手機在 Wi-Fi 上休息時，會被誤認為網路太慢。

## 0.1.8 - 2026-12-24

You can see which version of Lidlink your PC runs.

### New

- The window shows Lidlink's version at the top right. The icon next to the clock shows it too when you point at it.

### 中文

現在可以看到 PC 上的 Lidlink 是哪個版本。

- **新功能**：視窗右上方會顯示 Lidlink 的版本。把滑鼠移到時鐘旁的圖示上，也看得到。

## 0.1.7 - 2026-12-24

The PC's desktop can take the shape of the screen you view it on, and one app can be shown by itself.

### New

- Adaptive Resolution: while you view the PC, its desktop switches to the supported resolution nearest to your screen or window. You can also pick a resolution yourself. Turn it on in the Lidlink app, in the computer's settings; it is off until you do. This needs version 1.0.3 or later of the app.

- One app at a time: show just one app's window instead of the whole desktop. Its window can take the shape of your screen or a size you pick. This also needs version 1.0.3 or later of the app.

### Fixed

- Shortcuts such as Ctrl+A could arrive as a plain letter in some apps, and text typed into Notepad on Windows 11 comes out wrong less often.
- On a slow connection the first picture comes several seconds sooner.
- Two devices can watch the same screen of the PC at once. Before, the second one stayed black.
- One pairing link used on two devices no longer makes them disconnect each other.
- Viewing the PC a few minutes after connecting from outside could wait for the first picture forever. The picture's path now stays open.
- With the PC's screen off, the first picture comes about a second sooner.

### Good to know

- The PC's own monitor changes too. Its resolution, or the app window's size, comes back about ten seconds after you leave. The resolution also comes back if Lidlink stops unexpectedly.

### 中文

PC 的桌面可以配合你觀看的螢幕調整，也可以只顯示一個 App。

- **新功能**：自適應解析度。連線觀看時，PC 會切換到最接近你的螢幕或視窗的解析度，也可以自己挑選。請在 Lidlink App 的電腦設定裡開啟，預設是關閉的。App 需要 1.0.3 或更新的版本。
- **新功能**：單一 App 顯示。可以只看一個 App 的視窗，不必看整個桌面；視窗大小可以配合你的螢幕，也可以自己挑選。App 同樣需要 1.0.3 或更新的版本。
- **修正**：在部分 App 按 Ctrl+A 這類快捷鍵時，有時只會打出字母；在 Windows 11 的記事本輸入文字也較少出錯。
- **修正**：網路較慢時，第一個畫面會快好幾秒出現。
- **修正**：兩台裝置可以同時看 PC 的同一個螢幕。以前第二台會一直黑畫面。
- **修正**：同一個配對連結用在兩台裝置上時，不會再互相把對方斷線。
- **修正**：從外面連上 PC 幾分鐘後才打開畫面時，有時會一直等不到第一個畫面。現在畫面的通道會保持暢通。
- **修正**：PC 的螢幕關著時，第一個畫面會快大約一秒出現。
- **請留意**：PC 自己的螢幕也會跟著改變。離開後約十秒會恢復原本的解析度或視窗大小；Lidlink 意外停止時，解析度也會恢復。

## 0.1.6 - 2026-12-23

Lock the PC from your phone, and send many files at once without losing any.

### New

- Lock the PC from the phone. This needs version 1.0.2 or later of the Lidlink app.

### Fixed

- Sending more than 16 files to the phone at once: they now go one after another and all arrive. Before, some were lost.
- When the phone suddenly loses its connection at home, the PC notices within seconds. Before, it could take more than a minute, with the PC's screens still darkened and the PC kept awake.
- Another device on your network can no longer easily keep your phone from connecting by opening many connections to the PC.

### Good to know

- From outside your home network, the pairing code now works only while the window shows it and for three minutes after. Phones already paired are not affected.

### 中文

用手機就能鎖定 PC，一次傳很多檔案也不會漏掉。

- **新功能**：可以從手機鎖定 PC。手機上的 Lidlink 需要 1.0.2 或更新的版本。
- **修正**：一次傳送超過 16 個檔案到手機時，現在會一個接一個傳，全部送達。以前會漏掉一部分。
- **修正**：在家中手機突然斷線時，PC 幾秒內就會發現。以前可能要一分多鐘，這段時間 PC 的螢幕仍然是暗的，也不會進入睡眠。
- **修正**：同一個網路內的其他裝置，不能再輕易用大量連線擋住你的手機。
- **請注意**：從外面的網路配對時，配對碼只在視窗顯示時和之後三分鐘內有效。已經配對的手機不受影響。

## 0.1.5 - 2026-12-22

A smoother picture when you connect from outside, on more networks.

### Fixed

- Away from home, the picture can use its own direct path with more home routers, so a poor connection holds it up less. Where that path cannot open, the picture comes over the control connection, as before.

### 中文

從外面連線時，在更多網路環境下畫面會更順。

- **修正**：從外面連線時，畫面能在更多種家用路由器上走專用的直接通道，網路不好時比較不會停頓。通道打不開時，畫面會像以前一樣改走控制連線。

## 0.1.4 - 2026-12-22

Unlock the PC from your phone, and get a faster picture on Intel graphics.

### New

- See and use the Windows lock screen from the phone: type your PIN or password to unlock the PC.
- See and answer administrator prompts ("Do you want to allow this app to make changes to your device?") from the phone.

### Faster

- On PCs with Intel graphics, the PC gets each picture ready in about half the time (5 ms instead of 10 on the PC we measured) and holds a steady 60 frames a second there.

### Good to know

- The installer adds a Windows service, **Lidlink Desktop**, which the lock screen and administrator prompts need. Uninstalling Lidlink removes it.
- The sign-in screen right after the PC starts, before anyone has signed in, is still out of reach.

### 中文

用手機就能解鎖 PC，Intel 顯示晶片的畫面也更快。

- **新功能**：可以從手機看到並操作 Windows 鎖定畫面，輸入 PIN 或密碼解鎖。
- **新功能**：可以從手機看到並回答系統管理員確認視窗（「您是否要允許此 App 變更您的裝置？」）。
- **更快**：使用 Intel 顯示晶片的 PC，準備每張畫面的時間約減半（實測的 PC 從 10 毫秒降到 5 毫秒，並穩定維持每秒 60 張）。
- **請注意**：安裝程式會加入 Windows 服務 **Lidlink Desktop**，鎖定畫面和系統管理員確認視窗需要它；解除安裝時會一併移除。
- **請注意**：PC 剛開機、還沒有人登入過的登入畫面，目前仍無法操作。

## 0.1.3 - 2026-12-21

See what leaves your PC, and turn it off if you like.

### New

- Two switches in the tray menu: **Connect from away** and **Check for updates**. Both are on at first. With **Connect from away** off, phones reach the PC only on the same network.
- The installer and the README say what Lidlink sends outside your PC, and to whom.

### 中文

清楚列出哪些資料會離開你的 PC，不想要可以關掉。

- **新功能**：系統匣選單多了「在外也能連線」和「自動檢查更新」兩個開關，預設都開啟。關掉「在外也能連線」後，手機只能在同一個網路內連到這台 PC。
- **新功能**：安裝程式和 README 會說明 Lidlink 把哪些資料送到 PC 以外的地方、送給誰。

## 0.1.2 - 2026-12-21

Nothing changes in how Lidlink works.

### Changed

- The installer now includes the licenses of Lidlink and of the open-source software in it.

### 中文

Lidlink 的功能沒有變動。

- **變更**：安裝程式現在附上 Lidlink 和所用開放原始碼軟體的授權條款。

## 0.1.1 - 2026-12-21

Lidlink now asks for a newer Windows 10.

### Changed

- Lidlink needs Windows 11, or Windows 10 version 2004 or later. On earlier versions, darkening the PC's screens would also darken the picture on the phone, so the installer stops there.

### 中文

Windows 10 的最低版本提高了。

- **變更**：需要 Windows 11，或 Windows 10 2004 以上版本。在更舊的版本上，把 PC 螢幕變暗會連手機上的畫面一起變暗，所以安裝程式不會繼續安裝。

## 0.1.0 - 2026-12-21

The first release: control a Windows PC from the Lidlink app on iPhone and iPad.

### New

- See every connected display and hear the PC's sound.
- Use the mouse, scrolling, zoom, keyboard and Apple Pencil from the phone or iPad.
- Share the clipboard both ways: text, pictures and files.
- Send files either way, and browse the PC's folders from the Files app.
- Darken the PC's own screens while you work on it from the phone.
- Put the PC to sleep, restart it or shut it down, and wake other computers on the same network.
- Add a PC by scanning its QR code, or from a phone nearby by comparing six digits and allowing it on the PC.
- Connect at home, or from outside without a VPN or opening ports.

### 中文

第一個版本：用 iPhone 和 iPad 上的 Lidlink app 控制 Windows PC。

- **新功能**：看到每一個螢幕，也聽得到 PC 的聲音。
- **新功能**：從手機或 iPad 使用滑鼠、捲動、縮放、鍵盤和 Apple Pencil。
- **新功能**：剪貼簿雙向共用文字、圖片和檔案。
- **新功能**：雙向傳送檔案，也能從「檔案」app 瀏覽 PC 的資料夾。
- **新功能**：用手機操作時，可以把 PC 的螢幕變暗。
- **新功能**：讓 PC 睡眠、重新啟動或關機，也能喚醒同一個網路上的其他電腦。
- **新功能**：掃描 QR code 加入 PC；手機在附近時，也可以比對六位數字，再到 PC 上按允許。
- **新功能**：在家可以連，在外面也可以連，不需要 VPN，也不用開 port。
