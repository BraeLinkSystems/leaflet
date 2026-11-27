use std::{
    collections::HashMap,
    iter::FromIterator,
    sync::{Arc, Mutex},
};

use sciter::Value;

use hbb_common::{
    allow_err,
    config::{LocalConfig, PeerConfig},
    log,
};

#[cfg(not(feature = "flutter"))]
use crate::ui_session_interface::Session;
use crate::{common::get_app_name, ipc, ui_interface::*};

mod cm;
#[cfg(feature = "inline")]
pub mod inline;
pub mod remote;

#[allow(dead_code)]
type Status = (i32, bool, i64, String);

lazy_static::lazy_static! {
    // stupid workaround for https://sciter.com/forums/topic/crash-on-latest-tis-mac-sdk-sometimes/
    static ref STUPID_VALUES: Mutex<Vec<Arc<Vec<Value>>>> = Default::default();
}

#[cfg(not(feature = "flutter"))]
lazy_static::lazy_static! {
    pub static ref CUR_SESSION: Arc<Mutex<Option<Session<remote::SciterHandler>>>> = Default::default();
}

struct UIHostHandler;

pub fn start(args: &mut [String]) {
    #[cfg(target_os = "macos")]
    crate::platform::delegate::show_dock();
    #[cfg(all(target_os = "linux", feature = "inline"))]
    {
        let app_dir = std::env::var("APPDIR").unwrap_or("".to_string());
        let mut so_path = "/usr/share/rustdesk/libsciter-gtk.so".to_owned();
        for (prefix, dir) in [
            ("", "/usr"),
            ("", "/app"),
            (&app_dir, "/usr"),
            (&app_dir, "/app"),
        ]
        .iter()
        {
            let path = format!("{prefix}{dir}/share/rustdesk/libsciter-gtk.so");
            if std::path::Path::new(&path).exists() {
                so_path = path;
                break;
            }
        }
        sciter::set_library(&so_path).ok();
    }
    #[cfg(windows)]
    // Check if there is a sciter.dll nearby.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sciter_dll_path = parent.join("sciter.dll");
            if sciter_dll_path.exists() {
                // Try to set the sciter dll.
                let p = sciter_dll_path.to_string_lossy().to_string();
                log::debug!("Found dll:{}, \n {:?}", p, sciter::set_library(&p));
            }
        }
    }
    // https://github.com/c-smile/sciter-sdk/blob/master/include/sciter-x-types.h
    // https://github.com/rustdesk/rustdesk/issues/132#issuecomment-886069737
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::GfxLayer(
        sciter::GFX_LAYER::WARP
    )));
    use sciter::SCRIPT_RUNTIME_FEATURES::*;
    allow_err!(sciter::set_options(sciter::RuntimeOptions::ScriptFeatures(
        ALLOW_FILE_IO as u8 | ALLOW_SOCKET_IO as u8 | ALLOW_EVAL as u8 | ALLOW_SYSINFO as u8
    )));
    let mut frame = sciter::WindowBuilder::main_window().create();
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::UxTheming(true)));
    frame.set_title(&crate::get_app_name());
    #[cfg(target_os = "macos")]
    crate::platform::delegate::make_menubar(frame.get_host(), args.is_empty());
    #[cfg(windows)]
    crate::platform::try_set_window_foreground(frame.get_hwnd() as _);
    let page;
    if args.len() > 1 && args[0] == "--play" {
        args[0] = "--connect".to_owned();
        let path: std::path::PathBuf = (&args[1]).into();
        let id = path
            .file_stem()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        args[1] = id;
    }
    if args.is_empty() {
        std::thread::spawn(move || check_zombie());
        crate::common::check_software_update();
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "index.html";
        // Start pulse audio local server.
        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);
    } else if args[0] == "--install" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "install.html";
    } else if args[0] == "--cm" {
        frame.register_behavior("connection-manager", move || {
            Box::new(cm::SciterConnectionManager::new())
        });
        page = "cm.html";
        *cm::HIDE_CM.lock().unwrap() = crate::ipc::get_config("hide_cm")
            .ok()
            .flatten()
            .unwrap_or_default()
            == "true";
    } else if (args[0] == "--connect"
        || args[0] == "--file-transfer"
        || args[0] == "--port-forward"
        || args[0] == "--rdp")
        && args.len() > 1
    {
        #[cfg(windows)]
        {
            let hw = frame.get_host().get_hwnd();
            crate::platform::windows::enable_lowlevel_keyboard(hw as _);
        }
        let mut iter = args.iter();
        let Some(cmd) = iter.next() else {
            log::error!("Failed to get cmd arg");
            return;
        };
        let cmd = cmd.to_owned();
        let Some(id) = iter.next() else {
            log::error!("Failed to get id arg");
            return;
        };
        let id = id.to_owned();
        let pass = iter.next().unwrap_or(&"".to_owned()).clone();
        let args: Vec<String> = iter.map(|x| x.clone()).collect();
        frame.set_title(&id);
        frame.register_behavior("native-remote", move || {
            let handler =
                remote::SciterSession::new(cmd.clone(), id.clone(), pass.clone(), args.clone());
            #[cfg(not(feature = "flutter"))]
            {
                *CUR_SESSION.lock().unwrap() = Some(handler.inner());
            }
            Box::new(handler)
        });
        page = "remote.html";
    } else {
        log::error!("Wrong command: {:?}", args);
        return;
    }
    #[cfg(feature = "inline")]
    {
        let html = if page == "index.html" {
            inline::get_index()
        } else if page == "cm.html" {
            inline::get_cm()
        } else if page == "install.html" {
            inline::get_install()
        } else {
            inline::get_remote()
        };
        frame.load_html(html.as_bytes(), Some(page));
    }
    #[cfg(not(feature = "inline"))]
    frame.load_file(&format!(
        "file://{}/src/ui/{}",
        std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or("".to_owned()),
        page
    ));
    let hide_cm = *cm::HIDE_CM.lock().unwrap();
    if !args.is_empty() && args[0] == "--cm" && hide_cm {
        // run_app calls expand(show) + run_loop, we use collapse(hide) + run_loop instead to create a hidden window
        frame.collapse(true);
        frame.run_loop();
        return;
    }
    frame.run_app();
}

struct UI {}

impl UI {
    fn recent_sessions_updated(&self) -> bool {
        recent_sessions_updated()
    }

    fn get_id(&self) -> String {
        ipc::get_id()
    }

    fn temporary_password(&mut self) -> String {
        temporary_password()
    }

    fn update_temporary_password(&self) {
        update_temporary_password()
    }

    fn set_permanent_password(&self, password: String) {
        let _ = set_permanent_password_with_result(password);
    }

    fn is_local_permanent_password_set(&self) -> bool {
        is_local_permanent_password_set()
    }

    fn is_permanent_password_set(&self) -> bool {
        is_permanent_password_set()
    }

    fn get_remote_id(&mut self) -> String {
        LocalConfig::get_remote_id()
    }

    fn set_remote_id(&mut self, id: String) {
        LocalConfig::set_remote_id(&id);
    }

    fn goto_install(&mut self) {
        goto_install();
    }

    fn install_me(&mut self, _options: String, _path: String) {
        install_me(_options, _path, false, false);
    }

    fn update_me(&self, _path: String) {
        update_me(_path);
    }

    fn run_without_install(&self) {
        run_without_install();
    }

    fn show_run_without_install(&self) -> bool {
        show_run_without_install()
    }

    fn get_license(&self) -> String {
        get_license()
    }

    fn get_option(&self, key: String) -> String {
        get_option(key)
    }

    fn get_local_option(&self, key: String) -> String {
        get_local_option(key)
    }

    fn set_local_option(&self, key: String, value: String) {
        set_local_option(key, value);
    }

    fn peer_has_password(&self, id: String) -> bool {
        peer_has_password(id)
    }

    fn forget_password(&self, id: String) {
        forget_password(id)
    }

    fn get_peer_option(&self, id: String, name: String) -> String {
        get_peer_option(id, name)
    }

    fn set_peer_option(&self, id: String, name: String, value: String) {
        set_peer_option(id, name, value)
    }

    fn using_public_server(&self) -> bool {
        crate::using_public_server()
    }

    fn is_incoming_only(&self) -> bool {
        hbb_common::config::is_incoming_only()
    }

    pub fn is_outgoing_only(&self) -> bool {
        hbb_common::config::is_outgoing_only()
    }

    pub fn is_custom_client(&self) -> bool {
        crate::common::is_custom_client()
    }

    pub fn is_disable_settings(&self) -> bool {
        hbb_common::config::is_disable_settings()
    }

    pub fn is_disable_account(&self) -> bool {
        hbb_common::config::is_disable_account()
    }

    pub fn is_disable_installation(&self) -> bool {
        hbb_common::config::is_disable_installation()
    }

    pub fn is_disable_ab(&self) -> bool {
        hbb_common::config::is_disable_ab()
    }

    fn get_options(&self) -> Value {
        let hashmap: HashMap<String, String> =
            serde_json::from_str(&get_options()).unwrap_or_default();
        let mut m = Value::map();
        for (k, v) in hashmap {
            m.set_item(k, v);
        }
        m
    }

    fn test_if_valid_server(&self, host: String, test_with_proxy: bool) -> String {
        test_if_valid_server(host, test_with_proxy)
    }

    fn get_sound_inputs(&self) -> Value {
        Value::from_iter(get_sound_inputs())
    }

    fn set_options(&self, v: Value) {
        let mut m = HashMap::new();
        for (k, v) in v.items() {
            if let Some(k) = k.as_string() {
                if let Some(v) = v.as_string() {
                    if !v.is_empty() {
                        m.insert(k, v);
                    }
                }
            }
        }
        set_options(m);
    }

    fn set_option(&self, key: String, value: String) {
        set_option(key, value);
    }

    fn install_path(&mut self) -> String {
        install_path()
    }

    fn install_options(&self) -> String {
        install_options()
    }

    fn get_socks(&self) -> Value {
        Value::from_iter(get_socks())
    }

    fn set_socks(&self, proxy: String, username: String, password: String) {
        set_socks(proxy, username, password)
    }

    fn is_installed(&self) -> bool {
        is_installed()
    }

    fn get_supported_privacy_mode_impls(&self) -> String {
        serde_json::to_string(&crate::privacy_mode::get_supported_privacy_mode_impl())
            .unwrap_or_default()
    }

    fn is_root(&self) -> bool {
        is_root()
    }

    fn is_release(&self) -> bool {
        #[cfg(not(debug_assertions))]
        return true;
        #[cfg(debug_assertions)]
        return false;
    }

    fn is_share_rdp(&self) -> bool {
        is_share_rdp()
    }

    fn set_share_rdp(&self, _enable: bool) {
        set_share_rdp(_enable);
    }

    fn is_installed_lower_version(&self) -> bool {
        is_installed_lower_version()
    }

    fn closing(&mut self, x: i32, y: i32, w: i32, h: i32) {
        crate::server::input_service::fix_key_down_timeout_at_exit();
        LocalConfig::set_size(x, y, w, h);
    }

    fn get_size(&mut self) -> Value {
        let s = LocalConfig::get_size();
        let mut v = Vec::new();
        v.push(s.0);
        v.push(s.1);
        v.push(s.2);
        v.push(s.3);
        Value::from_iter(v)
    }

    fn get_mouse_time(&self) -> f64 {
        get_mouse_time()
    }

    fn check_mouse_time(&self) {
        check_mouse_time()
    }

    fn get_connect_status(&mut self) -> Value {
        let mut v = Value::array(0);
        let x = get_connect_status();
        v.push(x.status_num);
        v.push(x.key_confirmed);
        v.push(x.id);
        v
    }

    #[inline]
    fn get_peer_value(id: String, p: PeerConfig) -> Value {
        let values = vec![
            id,
            p.info.username.clone(),
            p.info.hostname.clone(),
            p.info.platform.clone(),
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ];
        Value::from_iter(values)
    }

    fn get_peer(&self, id: String) -> Value {
        let c = get_peer(id.clone());
        Self::get_peer_value(id, c)
    }

    fn get_fav(&self) -> Value {
        Value::from_iter(get_fav())
    }

    fn store_fav(&self, fav: Value) {
        let mut tmp = vec![];
        fav.values().for_each(|v| {
            if let Some(v) = v.as_string() {
                if !v.is_empty() {
                    tmp.push(v);
                }
            }
        });
        store_fav(tmp);
    }

    fn get_recent_sessions(&mut self) -> Value {
        // to-do: limit number of recent sessions, and remove old peer file
        let peers: Vec<Value> = PeerConfig::peers(None)
            .drain(..)
            .map(|p| Self::get_peer_value(p.0, p.2))
            .collect();
        Value::from_iter(peers)
    }

    fn get_icon(&mut self) -> String {
        get_icon()
    }

    fn remove_peer(&mut self, id: String) {
        PeerConfig::remove(&id);
    }

    fn remove_discovered(&mut self, id: String) {
        remove_discovered(id);
    }

    fn send_wol(&mut self, id: String) {
        crate::lan::send_wol(id)
    }

    fn new_remote(&mut self, id: String, remote_type: String, force_relay: bool) {
        new_remote(id, remote_type, force_relay)
    }

    fn is_process_trusted(&mut self, _prompt: bool) -> bool {
        is_process_trusted(_prompt)
    }

    fn is_can_screen_recording(&mut self, _prompt: bool) -> bool {
        is_can_screen_recording(_prompt)
    }

    fn is_installed_daemon(&mut self, _prompt: bool) -> bool {
        is_installed_daemon(_prompt)
    }

    fn get_error(&mut self) -> String {
        get_error()
    }

    fn is_login_wayland(&mut self) -> bool {
        is_login_wayland()
    }

    fn current_is_wayland(&mut self) -> bool {
        current_is_wayland()
    }

    fn get_software_update_url(&self) -> String {
        crate::SOFTWARE_UPDATE_URL.lock().unwrap().clone()
    }

    fn get_new_version(&self) -> String {
        get_new_version()
    }

    fn get_version(&self) -> String {
        get_version()
    }

    fn get_fingerprint(&self) -> String {
        get_fingerprint()
    }

    fn get_app_name(&self) -> String {
        get_app_name()
    }

    fn get_software_ext(&self) -> String {
        #[cfg(windows)]
        let p = "exe";
        #[cfg(target_os = "macos")]
        let p = "dmg";
        #[cfg(target_os = "linux")]
        let p = "deb";
        p.to_owned()
    }

    fn get_software_store_path(&self) -> String {
        let mut p = std::env::temp_dir();
        let name = crate::SOFTWARE_UPDATE_URL
            .lock()
            .unwrap()
            .split("/")
            .last()
            .map(|x| x.to_owned())
            .unwrap_or(crate::get_app_name());
        p.push(name);
        format!("{}.{}", p.to_string_lossy(), self.get_software_ext())
    }

    fn create_shortcut(&self, _id: String) {
        #[cfg(windows)]
        create_shortcut(_id)
    }

    fn discover(&self) {
        std::thread::spawn(move || {
            allow_err!(crate::lan::discover());
        });
    }

    fn get_lan_peers(&self) -> String {
        // let peers = get_lan_peers()
        //     .into_iter()
        //     .map(|mut peer| {
        //         (
        //             peer.remove("id").unwrap_or_default(),
        //             peer.remove("username").unwrap_or_default(),
        //             peer.remove("hostname").unwrap_or_default(),
        //             peer.remove("platform").unwrap_or_default(),
        //         )
        //     })
        //     .collect::<Vec<(String, String, String, String)>>();
        serde_json::to_string(&get_lan_peers()).unwrap_or_default()
    }

    fn get_uuid(&self) -> String {
        get_uuid()
    }

    fn open_url(&self, url: String) {
        #[cfg(windows)]
        let p = "explorer";
        #[cfg(target_os = "macos")]
        let p = "open";
        #[cfg(target_os = "linux")]
        let p = if std::path::Path::new("/usr/bin/firefox").exists() {
            "firefox"
        } else {
            "xdg-open"
        };
        allow_err!(std::process::Command::new(p).arg(url).spawn());
    }

    fn change_id(&self, id: String) {
        reset_async_job_status();
        let old_id = self.get_id();
        change_id_shared(id, old_id);
    }

    fn http_request(&self, url: String, method: String, body: Option<String>, header: String) {
        http_request(url, method, body, header)
    }

    fn post_request(&self, url: String, body: String, header: String) {
        post_request(url, body, header)
    }

    fn is_ok_change_id(&self) -> bool {
        hbb_common::machine_uid::get().is_ok()
    }

    fn get_async_job_status(&self) -> String {
        get_async_job_status()
    }

    fn get_http_status(&self, url: String) -> Option<String> {
        get_async_http_status(url)
    }

    fn t(&self, name: String) -> String {
        crate::client::translate(name)
    }

    fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    fn get_api_server(&self) -> String {
        get_api_server()
    }

    fn has_hwcodec(&self) -> bool {
        has_hwcodec()
    }

    fn has_vram(&self) -> bool {
        has_vram()
    }

    fn get_langs(&self) -> String {
        get_langs()
    }

    fn video_save_directory(&self, root: bool) -> String {
        video_save_directory(root)
    }

    fn handle_relay_id(&self, id: String) -> String {
        handle_relay_id(&id).to_owned()
    }

    fn get_login_device_info(&self) -> String {
        get_login_device_info_json()
    }

    fn support_remove_wallpaper(&self) -> bool {
        support_remove_wallpaper()
    }

    fn has_valid_2fa(&self) -> bool {
        has_valid_2fa()
    }

    fn generate2fa(&self) -> String {
        generate2fa()
    }

    pub fn verify2fa(&self, code: String) -> bool {
        verify2fa(code)
    }

    fn verify_login(&self, raw: String, id: String) -> bool {
        crate::verify_login(&raw, &id)
    }

    fn generate_2fa_img_src(&self, data: String) -> String {
        let v = qrcode_generator::to_png_to_vec(data, qrcode_generator::QrCodeEcc::Low, 128)
            .unwrap_or_default();
        let s = hbb_common::sodiumoxide::base64::encode(
            v,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        format!("data:image/png;base64,{s}")
    }

    pub fn check_hwcodec(&self) {
        check_hwcodec()
    }

    fn is_option_fixed(&self, key: String) -> bool {
        crate::ui_interface::is_option_fixed(&key)
    }

    fn get_builtin_option(&self, key: String) -> String {
        crate::ui_interface::get_builtin_option(&key)
    }

    fn is_remote_modify_enabled_by_control_permissions(&self) -> String {
        match crate::ui_interface::is_remote_modify_enabled_by_control_permissions() {
            Some(true) => "true",
            Some(false) => "false",
            None => "",
        }
        .to_string()
    }
}

impl sciter::EventHandler for UI {
    sciter::dispatch_script_call! {
        fn t(String);
        fn get_api_server();
        fn is_xfce();
        fn using_public_server();
        fn is_custom_client();
        fn is_outgoing_only();
        fn is_incoming_only();
        fn is_disable_settings();
        fn is_disable_account();
        fn is_disable_installation();
        fn is_disable_ab();
        fn get_id();
        fn temporary_password();
        fn update_temporary_password();
        fn set_permanent_password(String);
        fn is_local_permanent_password_set();
        fn is_permanent_password_set();
        fn get_remote_id();
        fn set_remote_id(String);
        fn closing(i32, i32, i32, i32);
        fn get_size();
        fn new_remote(String, String, bool);
        fn send_wol(String);
        fn remove_peer(String);
        fn remove_discovered(String);
        fn get_connect_status();
        fn get_mouse_time();
        fn check_mouse_time();
        fn get_recent_sessions();
        fn get_peer(String);
        fn get_fav();
        fn store_fav(Value);
        fn recent_sessions_updated();
        fn get_icon();
        fn install_me(String, String);
        fn is_installed();
        fn get_supported_privacy_mode_impls();
        fn is_root();
        fn is_release();
        fn set_socks(String, String, String);
        fn get_socks();
        fn is_share_rdp();
        fn set_share_rdp(bool);
        fn is_installed_lower_version();
        fn install_path();
        fn install_options();
        fn goto_install();
        fn is_process_trusted(bool);
        fn is_can_screen_recording(bool);
        fn is_installed_daemon(bool);
        fn get_error();
        fn is_login_wayland();
        fn current_is_wayland();
        fn get_options();
        fn get_option(String);
        fn get_local_option(String);
        fn set_local_option(String, String);
        fn get_peer_option(String, String);
        fn peer_has_password(String);
        fn forget_password(String);
        fn set_peer_option(String, String, String);
        fn get_license();
        fn test_if_valid_server(String, bool);
        fn get_sound_inputs();
        fn set_options(Value);
        fn set_option(String, String);
        fn get_software_update_url();
        fn get_new_version();
        fn get_version();
        fn get_fingerprint();
        fn update_me(String);
        fn show_run_without_install();
        fn run_without_install();
        fn get_app_name();
        fn get_software_store_path();
        fn get_software_ext();
        fn open_url(String);
        fn change_id(String);
        fn get_async_job_status();
        fn post_request(String, String, String);
        fn is_ok_change_id();
        fn create_shortcut(String);
        fn discover();
        fn get_lan_peers();
        fn get_uuid();
        fn has_hwcodec();
        fn has_vram();
        fn get_langs();
        fn video_save_directory(bool);
        fn handle_relay_id(String);
        fn get_login_device_info();
        fn support_remove_wallpaper();
        fn has_valid_2fa();
        fn generate2fa();
        fn generate_2fa_img_src(String);
        fn verify2fa(String);
        fn check_hwcodec();
        fn verify_login(String, String);
        fn is_option_fixed(String);
        fn get_builtin_option(String);
        fn is_remote_modify_enabled_by_control_permissions();
    }
}

impl sciter::host::HostHandler for UIHostHandler {
    fn on_graphics_critical_failure(&mut self) {
        log::error!("Critical rendering error: e.g. DirectX gfx driver error. Most probably bad gfx drivers.");
    }
}

#[cfg(not(target_os = "linux"))]
fn get_sound_inputs() -> Vec<String> {
    let mut out = Vec::new();
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    if let Ok(devices) = host.devices() {
        for device in devices {
            if device.default_input_config().is_err() {
                continue;
            }
            if let Ok(name) = device.name() {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn get_sound_inputs() -> Vec<String> {
    crate::platform::linux::get_pa_sources()
        .drain(..)
        .map(|x| x.1)
        .collect()
}

// sacrifice some memory
pub fn value_crash_workaround(values: &[Value]) -> Arc<Vec<Value>> {
    let persist = Arc::new(values.to_vec());
    STUPID_VALUES.lock().unwrap().push(persist.clone());
    persist
}

pub fn get_icon() -> String {
    // 128x128
    #[cfg(target_os = "macos")]
    // 128x128 on 160x160 canvas, then shrink to 128, mac looks better with padding
    {
        "data:image/png;base64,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".into()
    }
    #[cfg(not(target_os = "macos"))] // 128x128 no padding
    {
        "data:image/png;base64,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".into()
    }
}
