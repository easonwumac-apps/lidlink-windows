//! The window's and tray menu's words, English and Traditional Chinese (wording from the Mac app's zh-Hant strings).

use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    ZhHant,
}

/// `{}` marks where a name or number goes.
pub struct Words {
    pub locale: &'static str,
    pub ready: &'static str,
    pub is_connected: &'static str,
    pub and_more: &'static str,
    pub phone: &'static str,
    pub add_phone: &'static str,
    pub scan: &'static str,
    pub copy_link: &'static str,
    pub copied: &'static str,
    pub minutes: &'static str,
    pub phones: &'static str,
    pub none_yet: &'static str,
    pub connected_now: &'static str,
    pub added: &'static str,
    pub remove_question: &'static str,
    pub remove_detail: &'static str,
    pub remove: &'static str,
    pub cancel: &'static str,
    pub open_at_login: &'static str,
    pub away_later: &'static str,
    pub away: &'static str,
    pub away_off: &'static str,
    pub away_switch: &'static str,
    pub updates_switch: &'static str,
    pub no_lock_switch: &'static str,
    pub tray_show: &'static str,
    pub tray_none: &'static str,
    /// Followed by the phone's name.
    pub tray_connected: &'static str,
    pub tray_send_files: &'static str,
    pub tray_lift: &'static str,
    /// The new version goes in `{}`.
    pub tray_update: &'static str,
    pub curtain: &'static str,
    /// The phone's name goes in `{}`.
    pub ask_title: &'static str,
    pub ask_detail: &'static str,
    pub ask_allow: &'static str,
    pub ask_deny: &'static str,
    pub tray_quit: &'static str,
}

const EN: Words = Words {
    locale: "en-US",
    ready: "Ready for your phone",
    is_connected: "{} is connected",
    and_more: "{} and {} more connected",
    phone: "Phone",
    add_phone: "Add a phone",
    scan: "Scan with Lidlink on iPhone or iPad",
    copy_link: "Copy Link",
    copied: "Copied",
    minutes: "{} min",
    phones: "Phones",
    none_yet: "None yet",
    connected_now: "Connected now",
    added: "Added {}",
    remove_question: "Remove {}?",
    remove_detail: "This phone can no longer reach this PC.",
    remove: "Remove",
    cancel: "Cancel",
    open_at_login: "Open at login",
    away_later: "Reachable away from home once a phone is added",
    away: "Reachable away from home",
    away_off: "Away from home is off",
    away_switch: "Connect from away",
    updates_switch: "Check for updates",
    no_lock_switch: "Don't lock automatically while connected",
    tray_show: "Open Lidlink",
    tray_none: "No phone connected",
    tray_connected: "Connected: ",
    tray_send_files: "Send Files to Phone…",
    tray_lift: "Lift the Curtain",
    tray_update: "Download Lidlink {}",
    curtain: "In use from a phone with Lidlink\nTo lift it here, use the Lidlink icon in the taskbar (press the Windows key if the taskbar is hidden).",
    ask_title: "Allow \u{201C}{}\u{201D} to control this PC?",
    ask_detail: "Allow it only if the iPhone or iPad shows the same number.",
    ask_allow: "Allow",
    ask_deny: "Don\u{2019}t Allow",
    tray_quit: "Quit Lidlink",
};

const ZH: Words = Words {
    locale: "zh-TW",
    ready: "可連接手機",
    is_connected: "{} 已連線",
    and_more: "{} 和另外 {} 部已連線",
    phone: "手機",
    add_phone: "加入手機",
    scan: "用 iPhone 或 iPad 上的 Lidlink 掃描",
    copy_link: "拷貝連結",
    copied: "已拷貝",
    minutes: "{} 分鐘",
    phones: "手機",
    none_yet: "尚無",
    connected_now: "目前已連線",
    added: "已加入 {}",
    remove_question: "要移除「{}」嗎？",
    remove_detail: "移除後，這支手機將無法再連到這部電腦。",
    remove: "移除",
    cancel: "取消",
    open_at_login: "登入時打開",
    away_later: "加入手機後，離家也能連線",
    away: "離家也能連線",
    away_off: "在外連線已關閉",
    away_switch: "在外也能連線",
    updates_switch: "自動檢查更新",
    no_lock_switch: "連線時不要自動鎖定",
    tray_show: "打開 Lidlink",
    tray_none: "沒有已連線的手機",
    tray_connected: "已連線：",
    tray_send_files: "傳送檔案到手機…",
    tray_lift: "解除遮蔽",
    tray_update: "下載 Lidlink {}",
    curtain: "正由安裝 Lidlink 的手機使用中\n要在這裡解除，請使用工作列的 Lidlink 圖示（看不到工作列時，先按 Windows 鍵）。",
    ask_title: "允許「{}」控制這部電腦嗎？",
    ask_detail: "iPhone 或 iPad 顯示相同的數字時才允許。",
    ask_allow: "允許",
    ask_deny: "不允許",
    tray_quit: "結束 Lidlink",
};

impl Lang {
    /// zh-TW, zh-HK, zh-MO and neutral zh-Hant get Traditional Chinese.
    pub fn detect() -> Lang {
        match unsafe { GetUserDefaultUILanguage() } {
            0x0404 | 0x0C04 | 0x1404 | 0x7C04 => Lang::ZhHant,
            _ => Lang::En,
        }
    }

    pub fn words(self) -> &'static Words {
        match self {
            Lang::En => &EN,
            Lang::ZhHant => &ZH,
        }
    }
}

/// Fills the `{}` marks in order.
pub fn fill(template: &str, values: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = template;
    for value in values {
        let Some((head, tail)) = rest.split_once("{}") else { break };
        out.push_str(head);
        out.push_str(value);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// A localized short date for the Windows-epoch-free "seconds since 2001" the pairings use.
/// `locale` None is the user's own format.
pub fn short_date(locale: Option<&str>, swift_seconds: f64) -> String {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{GetDateFormatEx, DATE_SHORTDATE};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = ((swift_seconds + 978_307_200.0 + 11_644_473_600.0) * 10_000_000.0).max(0.0) as u64;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let name = locale.map(HSTRING::from);
    unsafe {
        if FileTimeToSystemTime(&file, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let mut buffer = [0u16; 64];
        let locale = name.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
        let n = GetDateFormatEx(locale, DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut buffer), PCWSTR::null());
        String::from_utf16_lossy(&buffer[..(n.max(1) as usize - 1)])
    }
}
