//! `kbctl` — 设备按键配置的 headless CLI（联调用，不依赖 Tauri/UI）。
//!
//! 用法见 `docs/上位机联调与使用手册.md`；与固件契约文档 §3.10 的字节基准一一对应。
//!
//! 只连私有 GATT 的 `DATA_TX/DATA_RX`，不碰 HID。

use std::process::ExitCode;
use std::time::{Duration, Instant};

use kb_devcfg::{
    decode_info, decode_key_cfg, decode_keymap, session::Outcome, BehaviorSet, HidStep, Info,
    KeyCfg, Request, Session, SLOT_COUNT, SLOT_NAMES, ST_OK,
};
use kb_protocol::FrameParser;
use kb_transport::{BleCfg, BleTransport, SidecarLaunch};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Options {
    address: Option<String>,
    name: String,
    timeout_ms: u64,
    retries: u8,
    no_ack: bool,
}

fn parse_options(args: &[String]) -> (Options, Vec<String>) {
    let mut options = Options {
        address: None,
        name: "SF32".to_string(),
        timeout_ms: 250,
        retries: 3,
        no_ack: false,
    };
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--address" => {
                index += 1;
                options.address = args.get(index).cloned();
            }
            "--name" => {
                index += 1;
                options.name = args
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| "SF32".to_string());
            }
            "--timeout-ms" => {
                index += 1;
                if let Some(value) = args.get(index).and_then(|text| text.parse().ok()) {
                    options.timeout_ms = value;
                }
            }
            "--retries" => {
                index += 1;
                if let Some(value) = args.get(index).and_then(|text| text.parse().ok()) {
                    options.retries = value;
                }
            }
            "--no-ack" => options.no_ack = true,
            other => rest.push(other.to_string()),
        }
        index += 1;
    }
    (options, rest)
}

fn run(args: &[String]) -> Result<(), String> {
    let (options, command) = parse_options(args);
    if command.is_empty() {
        usage();
        return Ok(());
    }

    let started = Instant::now();
    let mut runner = Runner::connect(&options, started)?;

    match command[0].as_str() {
        "info" => {
            let info = runner.request_info()?;
            println!(
                "{} INFO proto={} slots={} max_steps={} max_keys={} cfg_seq={} fw_build={}",
                stamp(started),
                info.proto_ver,
                info.slot_count,
                info.max_steps,
                info.max_keys,
                info.cfg_seq,
                info.fw_build
            );
        }
        "keymap" => {
            let names = runner.request_keymap()?;
            for (slot, name) in names.iter().enumerate() {
                println!("{} KEYMAP slot={:>2} name={}", stamp(started), slot, name);
            }
        }
        "get" => {
            let slot = parse_slot(command.get(1))?;
            let cfg = runner.request_get(slot)?;
            print_slot(started, slot, &cfg, runner.names.as_deref());
        }
        "dump" => {
            let names = runner
                .request_keymap()
                .unwrap_or_else(|_| SLOT_NAMES.iter().map(|name| (*name).to_string()).collect());
            runner.names = Some(names.clone());
            for slot in 0..SLOT_COUNT as u8 {
                match runner.request_get(slot) {
                    Ok(cfg) => print_slot(started, slot, &cfg, Some(&names)),
                    Err(error) => println!("{} GET slot={} failed: {error}", stamp(started), slot),
                }
            }
        }
        "set-macro" => {
            let slot = parse_slot(command.get(1))?;
            let steps = parse_steps(&command[2..])?;
            let cfg = KeyCfg::hid(steps).map_err(|error| error.to_string())?;
            kb_devcfg::validate_macro(&cfg).map_err(|error| error.to_string())?;
            runner.request_set(Request::set_macro(slot, &cfg))?;
            let expected = kb_devcfg::expected_key_cfg(kb_devcfg::KIND_MACRO, &cfg);
            runner.request_commit()?;
            runner.verify(slot, &expected)?;
            println!(
                "{} SET slot={} status=OK steps={} (verified)",
                stamp(started),
                slot,
                cfg.step_count
            );
        }
        "set-behavior" => {
            let slot = parse_slot(command.get(1))?;
            let action_id: u8 = command
                .get(2)
                .ok_or_else(|| "用法: set-behavior <slot> <action_id>".to_string())?
                .parse()
                .map_err(|_| "action_id 必须是 0..255".to_string())?;
            let trigger = kb_devcfg::TRIG_PRESS
                | if command.iter().any(|arg| arg == "--release") {
                    kb_devcfg::TRIG_RELEASE
                } else {
                    0
                };
            let behavior = BehaviorSet::new(trigger, action_id);
            kb_devcfg::validate_behavior(&behavior).map_err(|error| error.to_string())?;
            runner.request_set(Request::set_behavior(slot, &behavior))?;
            let expected = kb_devcfg::expected_key_cfg(
                kb_devcfg::KIND_BEHAVIOR,
                &KeyCfg::behavior(trigger, action_id),
            );
            runner.request_commit()?;
            runner.verify(slot, &expected)?;
            println!(
                "{} SET slot={} status=OK behavior action_id={} (verified)",
                stamp(started),
                slot,
                action_id
            );
        }
        "set-none" => {
            let slot = parse_slot(command.get(1))?;
            runner.request_set(Request::clear(slot))?;
            let expected = kb_devcfg::expected_key_cfg(kb_devcfg::KIND_CLEAR, &KeyCfg::none());
            runner.request_commit()?;
            runner.verify(slot, &expected)?;
            println!(
                "{} CLEAR slot={} status=OK (verified)",
                stamp(started),
                slot
            );
        }
        "commit" => {
            runner.request_commit()?;
            println!("{} COMMIT status=OK", stamp(started));
        }
        "reset" => {
            runner.request_reset()?;
            println!("{} RESET status=OK (RAM) + COMMIT", stamp(started));
        }
        "listen" => {
            println!(
                "{} LISTEN ack={}（Ctrl+C 退出）",
                stamp(started),
                !options.no_ack
            );
            runner.listen()?;
        }
        other => return Err(format!("未知命令：{other}")),
    }

    runner.close();
    Ok(())
}

fn usage() {
    println!(
        r#"kbctl — 键盘设备配置 CLI

用法:
  kbctl [--address AA:BB:..] [--name SF32] [--timeout-ms 250] [--retries 3] <命令>

命令:
  info                         读 INFO（协议版本/槽位数/cfg_seq）
  keymap                       读槽位→键名表
  get <slot>                   读一个槽位（0..19）
  dump                         读全部 20 个槽位
  set-macro <slot> --step ...  写 HID 宏（可多步），随后 COMMIT + 回读校验
  set-behavior <slot> <id>     写行为（action_id），随后 COMMIT + 回读校验
  set-none <slot>              清空为 NONE，随后 COMMIT + 回读校验
  commit                       把 RAM 配置落盘
  reset                        恢复出厂默认（RAM）并 COMMIT
  listen [--no-ack]            监听行为事件并自动回 ACK

--step 语法（与固件文档 §9.2 一致）:
  [delay_ms:]keyboard:mods+key+key    例如 "20:ctrl+0x06" / "0x1F"
  [delay_ms:]consumer:0x00E9          例如 "consumer:0x00E9"
  key = 0x1E / 30 / a-z / 0-9；mods = ctrl|shift|alt|gui
"#
    );
}

fn stamp(started: Instant) -> String {
    format!("[{:>7.3}s]", started.elapsed().as_secs_f64())
}

fn parse_slot(value: Option<&String>) -> Result<u8, String> {
    let slot: u8 = value
        .ok_or_else(|| "缺少 <slot>（0..19）".to_string())?
        .parse()
        .map_err(|_| "slot 必须是 0..19".to_string())?;
    if usize::from(slot) >= SLOT_COUNT {
        return Err(format!("slot 必须在 0..={}", SLOT_COUNT - 1));
    }
    Ok(slot)
}

fn print_slot(started: Instant, slot: u8, cfg: &KeyCfg, names: Option<&[String]>) {
    let name = names
        .and_then(|names| names.get(usize::from(slot)))
        .cloned()
        .unwrap_or_else(|| SLOT_NAMES[usize::from(slot)].to_string());
    let mode = match cfg.mode {
        kb_devcfg::MODE_HID => format!("hid steps={}", cfg.step_count),
        kb_devcfg::MODE_HOST => format!("host action_id={}", cfg.action_id),
        kb_devcfg::MODE_LOCAL => format!("local action_id={}", cfg.action_id),
        kb_devcfg::MODE_NONE => "none".to_string(),
        other => format!("mode={other}"),
    };
    println!(
        "{} GET slot={} {} mode={} trigger=0x{:02X}",
        stamp(started),
        slot,
        name,
        mode,
        cfg.trigger
    );
    if cfg.mode == kb_devcfg::MODE_HID {
        for (index, step) in cfg.steps[..usize::from(cfg.step_count)].iter().enumerate() {
            if step.report == kb_devcfg::REPORT_CONSUMER {
                println!(
                    "{}   step{} delay={} report=consumer usage=0x{:04X}",
                    stamp(started),
                    index,
                    step.delay_ms,
                    step.usage()
                );
            } else {
                let keys = step.keys();
                let used = &keys[..usize::from(step.key_count())];
                let keys_text = if used.is_empty() {
                    "-".to_string()
                } else {
                    used.iter()
                        .map(|key| format!("{key:02X}"))
                        .collect::<Vec<_>>()
                        .join("")
                };
                println!(
                    "{}   step{} delay={} report=keyboard mods=0x{:02X} keys={}",
                    stamp(started),
                    index,
                    step.delay_ms,
                    step.mods(),
                    keys_text
                );
            }
        }
    }
}

/// `[delay:]keyboard:mods+key...` / `[delay:]consumer:0x00E9` / `[delay:]key`
fn parse_steps(args: &[String]) -> Result<Vec<HidStep>, String> {
    let mut specs = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--step" {
            index += 1;
            specs.push(
                args.get(index)
                    .ok_or_else(|| "--step 后面缺少表达式".to_string())?
                    .clone(),
            );
        } else {
            specs.push(args[index].clone());
        }
        index += 1;
    }
    if specs.is_empty() {
        return Err("至少需要一个 --step".to_string());
    }
    specs.iter().map(|spec| parse_step(spec)).collect()
}

fn parse_step(spec: &str) -> Result<HidStep, String> {
    let mut rest = spec.trim();
    let mut delay_ms = 0u16;
    // 前缀是纯数字 + ':' 时才是 delay（避免把 consumer: 当 delay）。
    if let Some((head, tail)) = rest.split_once(':') {
        if !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()) {
            delay_ms = head.parse().map_err(|_| "delay_ms 太大".to_string())?;
            rest = tail;
        }
    }
    if let Some(tail) = rest.strip_prefix("consumer:") {
        let usage = parse_number(tail)? as u16;
        return Ok(HidStep::consumer(delay_ms, usage));
    }
    let rest = rest.strip_prefix("keyboard:").unwrap_or(rest);
    let mut mods = 0u8;
    let mut keys = Vec::new();
    for token in rest.split('+').filter(|token| !token.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= 0x01,
            "shift" => mods |= 0x02,
            "alt" => mods |= 0x04,
            "gui" | "win" => mods |= 0x08,
            _ => keys.push(parse_number(token)? as u8),
        }
    }
    HidStep::keyboard(delay_ms, mods, &keys).map_err(|error| error.to_string())
}

fn parse_number(text: &str) -> Result<u32, String> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).map_err(|_| format!("非法数值：{text}"));
    }
    if let Some(ascii) = text.chars().next() {
        if text.len() == 1 {
            if ascii.is_ascii_alphabetic() {
                let lower = ascii.to_ascii_lowercase() as u8;
                return Ok(u32::from(lower - b'a' + 0x04));
            }
            if ascii.is_ascii_digit() {
                return Ok(u32::from(ascii as u8 - b'0' + 0x1E));
            }
        }
    }
    text.parse().map_err(|_| format!("非法数值：{text}"))
}

struct Runner {
    transport: BleTransport,
    parser: FrameParser,
    session: Session,
    names: Option<Vec<String>>,
    started: Instant,
    disconnected: bool,
    /// `--no-ack` 时置 false：收到行为事件只打印，不回 `EVENT_ACK`
    /// （设备会在 150 ms 后重发，3 次后丢弃——用于验证重发/ACK）。
    ack_enabled: bool,
}

impl Runner {
    fn connect(options: &Options, started: Instant) -> Result<Self, String> {
        let mut transport = BleTransport::new(SidecarLaunch::default());
        let cfg = BleCfg {
            address: options.address.clone(),
            name: Some(options.name.clone()),
            paired_only: false,
            scan_timeout_ms: 6000,
        };
        let link = transport.open_ble(&cfg).map_err(|error| error.message())?;
        let session = Session::new(options.timeout_ms, options.retries);
        println!(
            "{} LINK connected address={} mtu={} max_payload={}",
            stamp(started),
            link.address,
            link.mtu,
            link.max_payload
        );
        Ok(Self {
            transport,
            parser: FrameParser::new(link.max_payload),
            session,
            names: None,
            started,
            disconnected: false,
            ack_enabled: !options.no_ack,
        })
    }

    fn close(&mut self) {
        let _ = self.transport.close_link();
    }

    fn step(&mut self) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for event in self.transport.drain_events() {
            match event {
                kb_transport::TransportEvent::Bytes(bytes) => {
                    for frame in self.parser.feed(&bytes) {
                        let out = self.session.on_frame(&frame);
                        if self.ack_enabled {
                            if let Some(ack) = out.ack {
                                let _ = self.transport.write_frame(&ack);
                            }
                        }
                        outcomes.extend(out.outcomes);
                    }
                }
                kb_transport::TransportEvent::Disconnected { detail, .. } => {
                    eprintln!(
                        "{} LINK LOST {}",
                        stamp(self.started),
                        detail.unwrap_or_default()
                    );
                    self.disconnected = true;
                    outcomes.extend(self.session.on_link_down());
                }
                kb_transport::TransportEvent::Error(error) => {
                    eprintln!("{} LINK ERROR {}", stamp(self.started), error.message());
                }
                _ => {}
            }
        }
        let tick = self.session.tick(now_ms());
        if let Some(frame) = tick.tx {
            if let Err(error) = self.transport.write_frame(&frame) {
                eprintln!("{} TX failed: {}", stamp(self.started), error.message());
            }
        }
        outcomes.extend(tick.outcomes);
        outcomes
    }

    fn wait(&mut self, seq: u16) -> Result<(kb_devcfg::MsgHeader, Vec<u8>), String> {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            for outcome in self.step() {
                match outcome {
                    Outcome::Response {
                        seq: got,
                        header,
                        body,
                    } if got == seq => return Ok((header, body)),
                    Outcome::Failed {
                        seq: got, reason, ..
                    } if got == seq => return Err(reason.to_string()),
                    Outcome::Event {
                        seq,
                        event,
                        duplicate,
                    } => {
                        print_event(self.started, seq, &event, duplicate);
                    }
                    _ => {}
                }
            }
            if self.disconnected {
                return Err("链路已断开".to_string());
            }
            if Instant::now() > deadline {
                return Err("等待设备响应超时".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn call(&mut self, request: Request) -> Result<(kb_devcfg::MsgHeader, Vec<u8>), String> {
        let seq = self
            .session
            .enqueue(request)
            .map_err(|error| error.to_string())?;
        self.wait(seq)
    }

    fn request_info(&mut self) -> Result<Info, String> {
        let (header, body) = self.call(Request::info())?;
        check_status(header.status)?;
        decode_info(&body).ok_or_else(|| "INFO 响应长度错误".to_string())
    }

    fn request_keymap(&mut self) -> Result<Vec<String>, String> {
        let (header, body) = self.call(Request::keymap())?;
        check_status(header.status)?;
        let mut names = SLOT_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>();
        for entry in decode_keymap(&body) {
            if let Some(target) = names.get_mut(usize::from(entry.slot)) {
                if !entry.name.is_empty() {
                    *target = entry.name;
                }
            }
        }
        self.names = Some(names.clone());
        Ok(names)
    }

    fn request_get(&mut self, slot: u8) -> Result<KeyCfg, String> {
        let (header, body) = self.call(Request::get(slot))?;
        check_status(header.status)?;
        decode_key_cfg(&body).ok_or_else(|| "GET 响应长度错误".to_string())
    }

    fn request_set(&mut self, request: Request) -> Result<(), String> {
        let (header, _) = self.call(request)?;
        check_status(header.status)
    }

    fn request_commit(&mut self) -> Result<(), String> {
        let (header, _) = self.call(Request::commit())?;
        check_status(header.status)
    }

    fn request_reset(&mut self) -> Result<(), String> {
        let (header, _) = self.call(Request::reset())?;
        check_status(header.status)?;
        self.request_commit().map_err(|error| error.to_string())
    }

    fn verify(&mut self, slot: u8, expected: &[u8; KeyCfg::LEN]) -> Result<(), String> {
        let (header, body) = self.call(Request::get(slot))?;
        check_status(header.status)?;
        if body.as_slice() != &expected[..] {
            return Err(format!(
                "回读不一致：设备未按写入生效\nexpected={}\n     got={}",
                hex(expected),
                hex(&body)
            ));
        }
        Ok(())
    }

    fn listen(&mut self) -> Result<(), String> {
        loop {
            for outcome in self.step() {
                if let Outcome::Event {
                    seq,
                    event,
                    duplicate,
                } = outcome
                {
                    print_event(self.started, seq, &event, duplicate);
                }
            }
            if self.disconnected {
                return Err("链路已断开".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn check_status(status: u8) -> Result<(), String> {
    if status == ST_OK {
        Ok(())
    } else {
        Err(format!(
            "设备返回 {}（{}）",
            kb_devcfg::status_name(status),
            kb_devcfg::status_message(status)
        ))
    }
}

fn print_event(started: Instant, seq: u16, event: &kb_devcfg::DeviceEvent, duplicate: bool) {
    println!(
        "{} EVENT seq=0x{:04X} slot={} raw_id={} event={} synthetic={}{} dev_ms={}",
        stamp(started),
        seq,
        event.slot,
        event.action_id,
        if event.pressed() { "press" } else { "release" },
        event.synthetic(),
        if duplicate { " (dup)" } else { "" },
        event.dev_ms
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_syntax_single_usage() {
        let step = parse_step("0x1F").unwrap();
        assert_eq!(step.delay_ms, 0);
        assert_eq!(step.mods(), 0);
        assert_eq!(step.key_count(), 1);
        assert_eq!(step.keys()[0], 0x1F);
    }

    #[test]
    fn step_syntax_delay_and_mods() {
        let step = parse_step("20:ctrl+0x06").unwrap();
        assert_eq!(step.delay_ms, 20);
        assert_eq!(step.mods(), 0x01);
        assert_eq!(step.keys()[0], 0x06);

        let step = parse_step("30:shift+a").unwrap();
        assert_eq!(step.delay_ms, 30);
        assert_eq!(step.mods(), 0x02);
        assert_eq!(step.keys()[0], 0x04);
    }

    #[test]
    fn step_syntax_consumer_and_digits() {
        let step = parse_step("consumer:0x00E9").unwrap();
        assert_eq!(step.report, kb_devcfg::REPORT_CONSUMER);
        assert_eq!(step.usage(), 0x00E9);

        let step = parse_step("2").unwrap();
        assert_eq!(step.keys()[0], 0x20); // '2' 按 HID 数字行：0x1E + 2
    }

    #[test]
    fn step_syntax_multi_key() {
        let step = parse_step("0x1E+0x1F").unwrap();
        assert_eq!(step.key_count(), 2);
        assert_eq!(step.keys()[..2], [0x1E, 0x1F]);
    }

    #[test]
    fn multiple_steps_accept_both_forms() {
        let steps = parse_steps(&[
            "--step".to_string(),
            "0x1F".to_string(),
            "20:0x20".to_string(),
        ])
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[1].delay_ms, 20);
    }

    #[test]
    fn no_ack_flag_is_parsed_from_any_position() {
        let args = ["listen", "--no-ack"]
            .iter()
            .map(|arg| arg.to_string())
            .collect::<Vec<_>>();
        let (options, rest) = parse_options(&args);
        assert!(options.no_ack, "--no-ack 必须解析进 Options");
        assert_eq!(rest, vec!["listen".to_string()]);

        let defaults = parse_options(&["info".to_string()]).0;
        assert!(!defaults.no_ack);
        assert_eq!(defaults.timeout_ms, 250);
        assert_eq!(defaults.retries, 3);
    }
}
