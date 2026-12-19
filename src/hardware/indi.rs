use crate::hardware::{
    CameraBackend, CameraFrame, CameraInfo, DiscoveredIndiDevice, MountBackend,
    telescope::MountState,
};
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::read::{GzDecoder, ZlibDecoder};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ==============================================================================
// INDI DATENMODELL & STREAMING TCP/XML-SESSION
// ==============================================================================

#[derive(Debug, Clone, Default)]
struct IndiNumberProp {
    state: String,
    values: HashMap<String, f64>,
    mins: HashMap<String, f64>,
    maxs: HashMap<String, f64>,
}

#[derive(Debug, Clone, Default)]
struct IndiSwitchProp {
    state: String,
    switches: HashMap<String, bool>,
}

#[derive(Debug, Clone)]
struct IndiBlobData {
    seq: u64,
    format: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Default)]
struct IndiCache {
    /// (device, prop_name) -> NumberVector
    numbers: HashMap<(String, String), IndiNumberProp>,
    /// (device, prop_name) -> SwitchVector
    switches: HashMap<(String, String), IndiSwitchProp>,
    /// (device, prop_name) -> letzter BLOB
    blobs: HashMap<(String, String), IndiBlobData>,
    /// Alle gesehenen Geräte + deren Property-Namen
    device_props: BTreeMap<String, Vec<String>>,
    blob_seq: u64,
    connected_ok: bool,
    last_error: Option<String>,
}

impl IndiCache {
    fn register_prop(&mut self, device: &str, prop: &str) {
        if device.is_empty() || prop.is_empty() {
            return;
        }
        let list = self.device_props.entry(device.to_string()).or_default();
        if !list.iter().any(|p| p == prop) {
            list.push(prop.to_string());
        }
    }
}

struct IndiSession {
    writer: Arc<Mutex<TcpStream>>,
    cache: Arc<(Mutex<IndiCache>, Condvar)>,
    stop: Arc<AtomicBool>,
    reader_handle: Option<thread::JoinHandle<()>>,
}

impl IndiSession {
    fn connect(host: &str, port: u16, timeout_ms: u64) -> Result<Self> {
        let addr_str = format!("{}:{}", host.trim(), port);
        let addr = addr_str
            .to_socket_addrs()
            .with_context(|| {
                crate::ui::i18n::l10n!(
                    "Could not resolve INDI host '{addr_str}'",
                    "INDI-Host '{addr_str}' konnte nicht aufgelöst werden",
                    addr_str = addr_str,
                )
            })?
            .next()
            .ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "No network address for '{addr_str}'",
                    "Keine Netzwerkadresse für '{addr_str}'",
                    addr_str = addr_str,
                ))
            })?;

        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms))
            .with_context(|| {
                crate::ui::i18n::l10n!(
                    "INDI connection to {addr_str} failed",
                    "INDI-Verbindung zu {addr_str} fehlgeschlagen",
                    addr_str = addr_str,
                )
            })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

        let reader_stream = stream.try_clone()?;
        let _ = reader_stream.set_read_timeout(Some(Duration::from_millis(80)));

        let writer = Arc::new(Mutex::new(stream));
        let cache = Arc::new((
            Mutex::new(IndiCache {
                connected_ok: true,
                ..IndiCache::default()
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));

        let cache_bg = Arc::clone(&cache);
        let stop_bg = Arc::clone(&stop);
        let reader_handle = thread::spawn(move || {
            indi_reader_loop(reader_stream, cache_bg, stop_bg);
        });

        Ok(Self {
            writer,
            cache,
            stop,
            reader_handle: Some(reader_handle),
        })
    }

    fn send_xml(&self, xml: &str) -> Result<()> {
        let mut w = self.writer.lock().map_err(|_| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI writer lock failed",
                "INDI Writer-Lock fehlgeschlagen"
            ))
        })?;
        w.write_all(xml.as_bytes())
            .context("INDI XML-Sendefehler")?;
        w.flush().ok();
        Ok(())
    }

    fn request_properties(&self, device: Option<&str>) -> Result<()> {
        let xml = match device {
            Some(d) => format!(
                "<getProperties version='1.7' device='{}'/>\n",
                xml_escape(d)
            ),
            None => "<getProperties version='1.7'/>\n".to_string(),
        };
        self.send_xml(&xml)
    }

    fn enable_blob(&self, device: &str, prop: Option<&str>, mode: &str) -> Result<()> {
        let xml = match prop {
            Some(p) => format!(
                "<enableBLOB device='{}' name='{}'>{mode}</enableBLOB>\n",
                xml_escape(device),
                xml_escape(p)
            ),
            None => format!(
                "<enableBLOB device='{}'>{mode}</enableBLOB>\n",
                xml_escape(device)
            ),
        };
        self.send_xml(&xml)
    }

    fn send_switch(&self, device: &str, prop: &str, switches: &[(&str, bool)]) -> Result<()> {
        let mut xml = format!(
            "<newSwitchVector device='{}' name='{}'>",
            xml_escape(device),
            xml_escape(prop)
        );
        for (name, on) in switches {
            let val = if *on { "On" } else { "Off" };
            xml.push_str(&format!(
                "<oneSwitch name='{}'>{val}</oneSwitch>",
                xml_escape(name)
            ));
        }
        xml.push_str("</newSwitchVector>\n");
        self.send_xml(&xml)
    }

    fn send_numbers(&self, device: &str, prop: &str, numbers: &[(&str, f64)]) -> Result<()> {
        let mut xml = format!(
            "<newNumberVector device='{}' name='{}'>",
            xml_escape(device),
            xml_escape(prop)
        );
        for (name, val) in numbers {
            xml.push_str(&format!(
                "<oneNumber name='{}'>{val:.6}</oneNumber>",
                xml_escape(name)
            ));
        }
        xml.push_str("</newNumberVector>\n");
        self.send_xml(&xml)
    }

    fn get_number(&self, device: &str, prop: &str, elem: &str) -> Option<f64> {
        let guard = self.cache.0.lock().ok()?;
        guard
            .numbers
            .get(&(device.to_string(), prop.to_string()))
            .and_then(|p| p.values.get(elem).copied())
    }

    fn get_number_prop(&self, device: &str, prop: &str) -> Option<IndiNumberProp> {
        let guard = self.cache.0.lock().ok()?;
        guard
            .numbers
            .get(&(device.to_string(), prop.to_string()))
            .cloned()
    }

    fn get_switch(&self, device: &str, prop: &str, elem: &str) -> Option<bool> {
        let guard = self.cache.0.lock().ok()?;
        guard
            .switches
            .get(&(device.to_string(), prop.to_string()))
            .and_then(|p| p.switches.get(elem).copied())
    }

    fn has_prop(&self, device: &str, prop: &str) -> bool {
        self.cache
            .0
            .lock()
            .ok()
            .and_then(|g| {
                g.device_props
                    .get(device)
                    .map(|l| l.iter().any(|p| p == prop))
            })
            .unwrap_or(false)
    }

    fn wait_for_prop(&self, device: &str, prop: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*self.cache;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        while Instant::now() < deadline {
            if guard
                .device_props
                .get(device)
                .map(|l| l.iter().any(|p| p == prop))
                .unwrap_or(false)
            {
                return true;
            }
            if !guard.connected_ok {
                return false;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            let (g, _) = match cv.wait_timeout(guard, rem.min(Duration::from_millis(100))) {
                Ok(v) => v,
                Err(_) => return false,
            };
            guard = g;
        }
        false
    }

    fn current_blob_seq(&self) -> u64 {
        self.cache.0.lock().map(|g| g.blob_seq).unwrap_or(0)
    }

    fn wait_for_blob(
        &self,
        device: &str,
        prop: &str,
        after_seq: u64,
        timeout: Duration,
    ) -> Result<IndiBlobData> {
        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*self.cache;
        let mut guard = lock.lock().map_err(|_| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI cache lock failed",
                "INDI Cache-Lock fehlgeschlagen"
            ))
        })?;
        let key = (device.to_string(), prop.to_string());
        while Instant::now() < deadline {
            if let Some(b) = guard.blobs.get(&key) {
                if b.seq > after_seq {
                    return Ok(b.clone());
                }
            }
            if !guard.connected_ok {
                let err = guard
                    .last_error
                    .clone()
                    .unwrap_or_else(|| crate::ui::i18n::t("INDI connection lost", "INDI-Verbindung unterbrochen").into());
                return Err(anyhow!("{err}"));
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            let (g, _) = cv
                .wait_timeout(guard, rem.min(Duration::from_millis(150)))
                .map_err(|_| {
                    anyhow!(crate::ui::i18n::l10n!(
                        "INDI condvar error",
                        "INDI Condvar-Fehler"
                    ))
                })?;
            guard = g;
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "INDI timeout waiting for image BLOB ({device}.{prop})",
            "INDI Timeout beim Warten auf Bild-BLOB ({device}.{prop})",
            device = device,
            prop = prop,
        )))
    }

    fn ensure_connected(&self, device: &str, timeout: Duration) -> Result<()> {
        if !self.wait_for_prop(device, "CONNECTION", Duration::from_secs(3)) {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "INDI device '{device}' was not reported by the server (check the device name).",
                "INDI-Gerät '{device}' wurde vom Server nicht gemeldet (Gerätename prüfen!).",
                device = device,
            )));
        }
        if self.get_switch(device, "CONNECTION", "CONNECT") != Some(true) {
            self.send_switch(
                device,
                "CONNECTION",
                &[("CONNECT", true), ("DISCONNECT", false)],
            )?;
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if self.get_switch(device, "CONNECTION", "CONNECT") == Some(true) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if self.get_switch(device, "CONNECTION", "CONNECT") != Some(true) {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "INDI device '{device}' could not be switched to CONNECT=On.",
                    "INDI-Gerät '{device}' konnte nicht auf CONNECT=On geschaltet werden.",
                    device = device,
                )));
            }
        }
        Ok(())
    }
}

impl Drop for IndiSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

/// Liest rohe TCP-Chunks vom INDI-Server, extrahiert vollständige Top-Level-XML-Elemente
/// und aktualisiert den gemeinsamen `IndiCache`.
fn indi_reader_loop(
    mut stream: TcpStream,
    cache: Arc<(Mutex<IndiCache>, Condvar)>,
    stop: Arc<AtomicBool>,
) {
    let mut acc: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut chunk = [0u8; 32 * 1024];

    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut chunk) {
            Ok(0) => {
                if let Ok(mut g) = cache.0.lock() {
                    g.connected_ok = false;
                    g.last_error = Some(
                        crate::ui::i18n::t(
                            "INDI server closed the connection",
                            "INDI-Server hat die Verbindung geschlossen",
                        )
                        .into(),
                    );
                }
                cache.1.notify_all();
                break;
            }
            Ok(n) => {
                acc.extend_from_slice(&chunk[..n]);
                drain_complete_xml_elements(&mut acc, &cache);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                continue;
            }
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    if let Ok(mut g) = cache.0.lock() {
                        g.connected_ok = false;
                        g.last_error = Some(format!("INDI TCP-Lesefehler: {e}"));
                    }
                    cache.1.notify_all();
                }
                break;
            }
        }
    }
}

/// Sucht im Puffer nach vollständigen INDI Top-Level-Elementen (`<tag .../>` oder `<tag ...>...</tag>`)
/// und parst sie sofort. Unvollständige Rest-Bytes (z. B. halbe BLOBs) bleiben sauber im Puffer.
fn drain_complete_xml_elements(buf: &mut Vec<u8>, cache: &Arc<(Mutex<IndiCache>, Condvar)>) {
    let mut offset = 0usize;

    loop {
        // Nächstes '<' suchen
        let Some(rel_start) = buf[offset..].iter().position(|&b| b == b'<') else {
            offset = buf.len();
            break;
        };
        let start = offset + rel_start;

        // Kommentare / XML-Deklaration überspringen (<!-- ... --> oder <? ... ?>)
        if buf[start..].starts_with(b"<!--") {
            if let Some(end_rel) = find_subslice(&buf[start + 4..], b"-->") {
                offset = start + 4 + end_rel + 3;
                continue;
            } else {
                offset = start;
                break;
            }
        }
        if buf[start..].starts_with(b"<?") {
            if let Some(end_rel) = find_subslice(&buf[start + 2..], b"?>") {
                offset = start + 2 + end_rel + 2;
                continue;
            } else {
                offset = start;
                break;
            }
        }

        // Ende des Öffnungs-Tags '>' suchen (Anführungszeichen beachten)
        let Some(open_end) = find_tag_end(&buf[start..]) else {
            offset = start;
            break;
        };
        let open_abs_end = start + open_end;

        // Self-closing Tag? (<.../>)
        if open_end >= 2 && buf[open_abs_end - 1] == b'/' {
            let elem = &buf[start..=open_abs_end];
            parse_indi_element(elem, cache);
            offset = open_abs_end + 1;
            continue;
        }

        // Tag-Name extrahieren
        let tag_slice = &buf[start + 1..open_abs_end];
        let tag_name_end = tag_slice
            .iter()
            .position(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
            .unwrap_or(tag_slice.len());
        let tag_name = &tag_slice[..tag_name_end];
        if tag_name.is_empty() || tag_name[0] == b'/' {
            offset = open_abs_end + 1;
            continue;
        }

        let mut close_pat = Vec::with_capacity(tag_name.len() + 3);
        close_pat.extend_from_slice(b"</");
        close_pat.extend_from_slice(tag_name);
        close_pat.push(b'>');

        if let Some(close_rel) = find_subslice(&buf[open_abs_end + 1..], &close_pat) {
            let elem_end = open_abs_end + 1 + close_rel + close_pat.len();
            let elem = &buf[start..elem_end];
            parse_indi_element(elem, cache);
            offset = elem_end;
        } else {
            // Noch nicht vollständig empfangen — auf weitere TCP-Pakete warten
            offset = start;
            break;
        }
    }

    if offset > 0 {
        buf.drain(..offset);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_tag_end(slice: &[u8]) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, &b) in slice.iter().enumerate() {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(i);
                }
            }
        }
    }
    None
}

fn attr_str(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> String {
    for a in e.attributes().flatten() {
        if a.key.as_ref() == key {
            return a
                .unescape_value()
                .map(|v| v.into_owned())
                .unwrap_or_default();
        }
    }
    String::new()
}

/// Parst ein einzelnes vollständiges INDI-XML-Element (`def/set Number/Switch/BLOB Vector`).
fn parse_indi_element(xml_bytes: &[u8], cache: &Arc<(Mutex<IndiCache>, Condvar)>) {
    let mut reader = Reader::from_reader(xml_bytes);
    reader.config_mut().trim_text(false);

    let mut cur_kind = "";
    let mut cur_device = String::new();
    let mut cur_prop = String::new();
    let mut cur_state = String::new();
    let mut cur_elem = String::new();
    let mut cur_blob_fmt = String::new();
    let mut cur_min: Option<f64> = None;
    let mut cur_max: Option<f64> = None;
    let mut cur_text = String::new();

    let mut num_vals: Vec<(String, f64, Option<f64>, Option<f64>)> = Vec::new();
    let mut sw_vals: Vec<(String, bool)> = Vec::new();
    let mut blob_val: Option<(String, String, Vec<u8>)> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let name = name_bytes.as_ref();
                match name {
                    b"defNumberVector" | b"setNumberVector" => {
                        cur_kind = "num";
                        cur_device = attr_str(e, b"device");
                        cur_prop = attr_str(e, b"name");
                        cur_state = attr_str(e, b"state");
                    }
                    b"defSwitchVector" | b"setSwitchVector" => {
                        cur_kind = "sw";
                        cur_device = attr_str(e, b"device");
                        cur_prop = attr_str(e, b"name");
                        cur_state = attr_str(e, b"state");
                    }
                    b"defBLOBVector" | b"setBLOBVector" => {
                        cur_kind = "blob";
                        cur_device = attr_str(e, b"device");
                        cur_prop = attr_str(e, b"name");
                        cur_state = attr_str(e, b"state");
                    }
                    b"defTextVector" | b"setTextVector" | b"defLightVector" | b"setLightVector" => {
                        cur_kind = "meta";
                        cur_device = attr_str(e, b"device");
                        cur_prop = attr_str(e, b"name");
                    }
                    b"defNumber" | b"oneNumber" => {
                        cur_elem = attr_str(e, b"name");
                        cur_min = attr_str(e, b"min").parse::<f64>().ok();
                        cur_max = attr_str(e, b"max").parse::<f64>().ok();
                        cur_text.clear();
                    }
                    b"defSwitch" | b"oneSwitch" => {
                        cur_elem = attr_str(e, b"name");
                        cur_text.clear();
                    }
                    b"defBLOB" | b"oneBLOB" => {
                        cur_elem = attr_str(e, b"name");
                        cur_blob_fmt = attr_str(e, b"format");
                        cur_text.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let name_bytes = e.name();
                let name = name_bytes.as_ref();
                if matches!(
                    name,
                    b"defNumberVector"
                        | b"setNumberVector"
                        | b"defSwitchVector"
                        | b"setSwitchVector"
                        | b"defBLOBVector"
                        | b"setBLOBVector"
                        | b"defTextVector"
                        | b"setTextVector"
                ) {
                    cur_device = attr_str(e, b"device");
                    cur_prop = attr_str(e, b"name");
                    if !cur_device.is_empty() && !cur_prop.is_empty() {
                        if let Ok(mut g) = cache.0.lock() {
                            g.register_prop(&cur_device, &cur_prop);
                        }
                        cache.1.notify_all();
                    }
                }
            }
            Ok(Event::Text(ref t)) => {
                if !cur_elem.is_empty() {
                    if let Ok(s) = std::str::from_utf8(t.as_ref()) {
                        cur_text.push_str(s);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let name = name_bytes.as_ref();
                match name {
                    b"defNumber" | b"oneNumber" => {
                        if let Ok(v) = cur_text.trim().parse::<f64>() {
                            num_vals.push((cur_elem.clone(), v, cur_min, cur_max));
                        }
                        cur_elem.clear();
                        cur_text.clear();
                    }
                    b"defSwitch" | b"oneSwitch" => {
                        let on = cur_text.trim().eq_ignore_ascii_case("On");
                        sw_vals.push((cur_elem.clone(), on));
                        cur_elem.clear();
                        cur_text.clear();
                    }
                    b"oneBLOB" => {
                        // Whitespace/Zeilenumbrüche aus Base64 entfernen & dekodieren
                        let compact: Vec<u8> = cur_text
                            .bytes()
                            .filter(|b| !b.is_ascii_whitespace())
                            .collect();
                        if !compact.is_empty() {
                            if let Ok(decoded) = BASE64.decode(&compact) {
                                blob_val = Some((cur_elem.clone(), cur_blob_fmt.clone(), decoded));
                            }
                        }
                        cur_elem.clear();
                        cur_text.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if cur_device.is_empty() || cur_prop.is_empty() {
        return;
    }

    if let Ok(mut g) = cache.0.lock() {
        g.register_prop(&cur_device, &cur_prop);
        let key = (cur_device, cur_prop);
        match cur_kind {
            "num" => {
                let entry = g.numbers.entry(key).or_default();
                if !cur_state.is_empty() {
                    entry.state = cur_state;
                }
                for (k, v, lo, hi) in num_vals {
                    entry.values.insert(k.clone(), v);
                    if let Some(m) = lo {
                        entry.mins.insert(k.clone(), m);
                    }
                    if let Some(m) = hi {
                        entry.maxs.insert(k, m);
                    }
                }
            }
            "sw" => {
                let entry = g.switches.entry(key).or_default();
                if !cur_state.is_empty() {
                    entry.state = cur_state;
                }
                for (k, v) in sw_vals {
                    entry.switches.insert(k, v);
                }
            }
            "blob" => {
                if let Some((_elem, fmt, bytes)) = blob_val {
                    g.blob_seq = g.blob_seq.wrapping_add(1);
                    let seq = g.blob_seq;
                    g.blobs.insert(
                        key,
                        IndiBlobData {
                            seq,
                            format: fmt,
                            bytes,
                        },
                    );
                }
            }
            _ => {}
        }
    }
    cache.1.notify_all();
}

// ==============================================================================
// FITS + ZLIB/GZIP DECODER FÜR INDI CCD1 BLOBS
// ==============================================================================

pub fn decode_indi_blob_to_frame(
    raw_blob: &[u8],
    format: &str,
) -> Result<(usize, usize, Vec<u16>)> {
    let fmt_l = format.trim().to_ascii_lowercase();
    let fits_bytes: Vec<u8> = if fmt_l.ends_with(".z") || fmt_l.ends_with(".zlib") {
        let mut dec = ZlibDecoder::new(raw_blob);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).context(crate::ui::i18n::t(
            "INDI zlib BLOB decompression failed",
            "INDI Zlib-BLOB Dekompression fehlgeschlagen",
        ))?;
        out
    } else if fmt_l.ends_with(".gz") {
        let mut dec = GzDecoder::new(raw_blob);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).context(crate::ui::i18n::t(
            "INDI gzip BLOB decompression failed",
            "INDI Gzip-BLOB Dekompression fehlgeschlagen",
        ))?;
        out
    } else {
        raw_blob.to_vec()
    };

    parse_fits_image(&fits_bytes)
}

/// Vollständiger FITS-2D/3D-Image-Parser (BITPIX 8 / 16 / 32 / -32 / -64 inkl. BZERO & BSCALE).
pub fn parse_fits_image(data: &[u8]) -> Result<(usize, usize, Vec<u16>)> {
    if data.len() < 2880 {
        return Err(anyhow!(
            "{}",
            crate::ui::i18n::l10n!(
                "FITS data too short ({} bytes, min. 2880)",
                "FITS-Daten zu kurz ({} Bytes, min. 2880)",
                data.len()
            )
        ));
    }

    let mut bitpix: i32 = 16;
    let mut naxis: usize = 2;
    let mut naxis1: usize = 0;
    let mut naxis2: usize = 0;
    let mut naxis3: usize = 1;
    let mut bzero: f64 = 0.0;
    let mut bscale: f64 = 1.0;

    let mut header_end_block = None;
    let mut pos = 0usize;
    while pos + 2880 <= data.len() {
        let block = &data[pos..pos + 2880];
        let mut found_end = false;
        for card in block.chunks_exact(80) {
            let line = std::str::from_utf8(card).unwrap_or("");
            let key = line.get(0..8).unwrap_or("").trim();
            if key == "END" {
                found_end = true;
                break;
            }
            if line.as_bytes().get(8..10) != Some(b"= ") {
                continue;
            }
            let val_part = line.get(10..80).unwrap_or("");
            let val_str = val_part.split('/').next().unwrap_or("").trim();
            match key {
                "BITPIX" => {
                    if let Ok(v) = val_str.parse::<i32>() {
                        bitpix = v;
                    }
                }
                "NAXIS" => {
                    if let Ok(v) = val_str.parse::<usize>() {
                        naxis = v;
                    }
                }
                "NAXIS1" => {
                    if let Ok(v) = val_str.parse::<usize>() {
                        naxis1 = v;
                    }
                }
                "NAXIS2" => {
                    if let Ok(v) = val_str.parse::<usize>() {
                        naxis2 = v;
                    }
                }
                "NAXIS3" => {
                    if let Ok(v) = val_str.parse::<usize>() {
                        naxis3 = v.max(1);
                    }
                }
                "BZERO" => {
                    if let Ok(v) = val_str.parse::<f64>() {
                        bzero = v;
                    }
                }
                "BSCALE" => {
                    if let Ok(v) = val_str.parse::<f64>() {
                        bscale = v;
                    }
                }
                _ => {}
            }
        }
        pos += 2880;
        if found_end {
            header_end_block = Some(pos);
            break;
        }
    }

    let data_start = header_end_block.ok_or_else(|| {
        anyhow!(crate::ui::i18n::l10n!(
            "FITS header has no END keyword",
            "FITS-Header enthält kein END-Keyword"
        ))
    })?;
    // Riesige Maße aus einem fehlerhaften Header würden beim Multiplizieren überlaufen
    if naxis < 2 || naxis1 == 0 || naxis2 == 0 || naxis1 > 32_768 || naxis2 > 32_768 || naxis3 > 4 {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "Invalid FITS image dimensions: NAXIS={naxis}, {naxis1}x{naxis2}",
            "Ungültige FITS-Bilddimensionen: NAXIS={naxis}, {naxis1}x{naxis2}",
            naxis = naxis,
            naxis1 = naxis1,
            naxis2 = naxis2,
        )));
    }
    let planes = if naxis >= 3 { naxis3 } else { 1 };
    let bpp = (bitpix.unsigned_abs() as usize) / 8;
    if bpp == 0 {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "Invalid FITS BITPIX={bitpix}",
            "Ungültiges FITS BITPIX={bitpix}",
            bitpix = bitpix,
        )));
    }

    let n_px = naxis1 * naxis2;
    let payload = &data[data_start..];
    let needed = n_px * planes * bpp;
    if payload.len() < needed {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "FITS pixel data incomplete ({} < {} bytes)",
            "FITS-Pixeldaten unvollständig ({} < {} Bytes)",
            payload.len(),
            needed
        )));
    }

    let read_phys = |idx: usize| -> f64 {
        let off = idx * bpp;
        let raw = match bitpix {
            8 => payload[off] as f64,
            16 => i16::from_be_bytes([payload[off], payload[off + 1]]) as f64,
            32 => i32::from_be_bytes(payload[off..off + 4].try_into().unwrap()) as f64,
            -32 => f32::from_be_bytes(payload[off..off + 4].try_into().unwrap()) as f64,
            -64 => f64::from_be_bytes(payload[off..off + 8].try_into().unwrap()),
            _ => 0.0,
        };
        bzero + bscale * raw
    };

    let mut out = vec![0u16; n_px];
    if planes == 1 {
        for i in 0..n_px {
            out[i] = read_phys(i).clamp(0.0, u16::MAX as f64) as u16;
        }
    } else {
        // FITS NAXIS=3 (Color Cube): Ebenen zu 16-Bit Luminanz mitteln
        for i in 0..n_px {
            let mut sum = 0.0;
            for p in 0..planes {
                sum += read_phys(p * n_px + i);
            }
            out[i] = (sum / planes as f64).clamp(0.0, u16::MAX as f64) as u16;
        }
    }

    Ok((naxis1, naxis2, out))
}

// ==============================================================================
// INDI GERÄTE-ERKENNUNG (DISCOVERY)
// ==============================================================================

pub fn discover_indi_devices(
    host: &str,
    port: u16,
    listen_ms: u64,
) -> Result<Vec<DiscoveredIndiDevice>> {
    let sess = IndiSession::connect(host, port, 1200)?;
    sess.request_properties(None)?;
    thread::sleep(Duration::from_millis(listen_ms.clamp(400, 5000)));

    let guard = sess
        .cache
        .0
        .lock()
        .map_err(|_| anyhow!("INDI Discovery Cache-Lock"))?;

    let mut out = Vec::new();
    for (dev, props) in &guard.device_props {
        let has = |p: &str| props.iter().any(|x| x == p);
        let is_camera = has("CCD_EXPOSURE") || has("CCD1") || has("CCD_INFO");
        let has_st4 = has("TELESCOPE_TIMED_GUIDE_NS") || has("TELESCOPE_TIMED_GUIDE_WE");
        let is_mount =
            has("EQUATORIAL_EOD_COORD") || has("EQUATORIAL_COORD") || (has_st4 && !is_camera);

        if is_camera || is_mount {
            out.push(DiscoveredIndiDevice {
                name: dev.clone(),
                is_camera,
                is_mount,
                has_st4,
            });
        }
    }
    Ok(out)
}

// ==============================================================================
// INDI CCD CAMERA BACKEND (ZWO, QHY, TOUPTEK, ATIK, CCD SIMULATOR, ST-4)
// ==============================================================================

pub struct IndiCamera {
    host: String,
    port: u16,
    device: String,
    desired_bin: u16,
    desired_gain: Option<i32>,
    session: Option<IndiSession>,
    sensor_width: usize,
    sensor_height: usize,
    gain_prop: Option<(String, String)>, // (prop_name, elem_name)
    info: Option<CameraInfo>,
}

impl IndiCamera {
    pub fn new(host: String, port: u16, device: String, binning: u16, gain: Option<i32>) -> Self {
        Self {
            host,
            port,
            device: device.trim().to_string(),
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            session: None,
            sensor_width: 0,
            sensor_height: 0,
            gain_prop: None,
            info: None,
        }
    }

    fn detect_gain_prop(sess: &IndiSession, dev: &str) -> Option<(String, String)> {
        // Verschiedene INDI-Kameratreiber verwenden leicht unterschiedliche Gain-Properties:
        let candidates = [
            ("CCD_GAIN", "GAIN"),
            ("CCD_CONTROLS", "Gain"), // ZWO ASI INDI
            ("GAIN", "GAIN"),         // QHY / ToupTek
        ];
        for (prop, elem) in candidates {
            if sess.get_number(dev, prop, elem).is_some() {
                return Some((prop.into(), elem.into()));
            }
        }
        None
    }

    fn apply_binning_and_frame(&mut self, bin: u16) -> (usize, usize, u16) {
        let b = bin.clamp(1, 4);
        let Some(sess) = self.session.as_ref() else {
            return (self.sensor_width.max(1), self.sensor_height.max(1), 1);
        };
        let mut eff_bin = 1u16;
        if sess.has_prop(&self.device, "CCD_BINNING") {
            let max_b = sess
                .get_number_prop(&self.device, "CCD_BINNING")
                .and_then(|p| p.maxs.get("HOR_BIN").copied())
                .unwrap_or(4.0)
                .clamp(1.0, 4.0) as u16;
            let clamped = b.clamp(1, max_b);
            if sess
                .send_numbers(
                    &self.device,
                    "CCD_BINNING",
                    &[("HOR_BIN", clamped as f64), ("VER_BIN", clamped as f64)],
                )
                .is_ok()
            {
                eff_bin = clamped;
            }
        }
        if sess.has_prop(&self.device, "CCD_FRAME") {
            let _ = sess.send_numbers(
                &self.device,
                "CCD_FRAME",
                &[
                    ("X", 0.0),
                    ("Y", 0.0),
                    ("WIDTH", self.sensor_width as f64),
                    ("HEIGHT", self.sensor_height as f64),
                ],
            );
        }
        let eff_w = (self.sensor_width / eff_bin as usize).max(1);
        let eff_h = (self.sensor_height / eff_bin as usize).max(1);
        (eff_w, eff_h, eff_bin)
    }
}

impl CameraBackend for IndiCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        if self.device.is_empty() {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Please enter an INDI camera name first or click 'Scan'.",
                "Bitte zuerst einen INDI-Kameranamen angeben oder 'Scannen' klicken."
            )));
        }

        let sess = IndiSession::connect(&self.host, self.port, 2500)?;
        sess.request_properties(Some(&self.device))?;
        sess.ensure_connected(&self.device, Duration::from_secs(5))?;

        // Kurz warten bis CCD_INFO & optionale ST-4-Properties publiziert sind
        let _ = sess.wait_for_prop(&self.device, "CCD_INFO", Duration::from_secs(3));
        let _ = sess.wait_for_prop(
            &self.device,
            "TELESCOPE_TIMED_GUIDE_NS",
            Duration::from_millis(80),
        );
        let _ = sess.enable_blob(&self.device, Some("CCD1"), "Also");
        let _ = sess.enable_blob(&self.device, None, "Also");

        if sess.has_prop(&self.device, "CCD_FRAME_TYPE") {
            let _ = sess.send_switch(&self.device, "CCD_FRAME_TYPE", &[("FRAME_LIGHT", true)]);
        }

        let max_x = sess
            .get_number(&self.device, "CCD_INFO", "CCD_MAX_X")
            .unwrap_or(1280.0)
            .max(1.0) as usize;
        let max_y = sess
            .get_number(&self.device, "CCD_INFO", "CCD_MAX_Y")
            .unwrap_or(960.0)
            .max(1.0) as usize;
        let pixel_size_um = sess
            .get_number(&self.device, "CCD_INFO", "CCD_PIXEL_SIZE")
            .or_else(|| sess.get_number(&self.device, "CCD_INFO", "CCD_PIXEL_SIZE_X"))
            .unwrap_or(2.9);
        let bpp = sess
            .get_number(&self.device, "CCD_INFO", "CCD_BITSPERPIXEL")
            .unwrap_or(16.0)
            .clamp(8.0, 16.0) as u32;
        let max_adu = if bpp >= 16 { 65535 } else { (1u32 << bpp) - 1 };

        let can_st4 = sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_NS")
            || sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_WE");

        self.gain_prop = Self::detect_gain_prop(&sess, &self.device);
        let (gain_min, gain_max) = if let Some((ref prop, ref elem)) = self.gain_prop {
            let p = sess.get_number_prop(&self.device, prop);
            (
                p.as_ref()
                    .and_then(|x| x.mins.get(elem).copied())
                    .map(|v| v.round() as i32),
                p.as_ref()
                    .and_then(|x| x.maxs.get(elem).copied())
                    .map(|v| v.round() as i32),
            )
        } else {
            (None, None)
        };

        if let (Some(g), Some((prop, elem))) = (self.desired_gain, &self.gain_prop) {
            let clamped = match (gain_min, gain_max) {
                (Some(lo), Some(hi)) => g.clamp(lo, hi),
                _ => g,
            };
            let _ = sess.send_numbers(&self.device, prop, &[(elem.as_str(), clamped as f64)]);
        }

        let gain = self.gain_prop.as_ref().and_then(|(prop, elem)| {
            sess.get_number(&self.device, prop, elem)
                .map(|v| v.round() as i32)
        });
        let sensor_temp_c =
            sess.get_number(&self.device, "CCD_TEMPERATURE", "CCD_TEMPERATURE_VALUE");
        // INDI-Kameratreiber melden ein Farbfilter-Mosaik ueber die Text-Eigenschaft CCD_CFA
        let is_color = sess.has_prop(&self.device, "CCD_CFA");

        self.sensor_width = max_x;
        self.sensor_height = max_y;
        self.session = Some(sess);

        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_frame(self.desired_bin);

        let info = CameraInfo {
            name: self.device.clone(),
            driver_label: format!("INDI @ {}:{}", self.host, self.port),
            width: eff_w,
            height: eff_h,
            pixel_size_um: pixel_size_um * eff_bin as f64,
            max_adu,
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: vec![1, 2, 3, 4],
            gain,
            gain_min,
            gain_max,
            sensor_temp_c,
            can_pulse_guide: can_st4,
            is_color,
            adc_bits: None,
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.abort_exposure();
        self.session = None;
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        if let Some(sess) = self.session.as_ref() {
            if sess.has_prop(&self.device, "CCD_ABORT_EXPOSURE") {
                let _ = sess.send_switch(&self.device, "CCD_ABORT_EXPOSURE", &[("ABORT", true)]);
            }
        }
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 {
            return Ok(());
        }
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI camera not connected",
                "INDI Kamera nicht verbunden"
            ))
        })?;
        send_indi_pulse(sess, &self.device, direction, duration_ms)
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let base_px = self
            .info
            .as_ref()
            .map(|i| i.pixel_size_um / i.bin_x.max(1) as f64)
            .unwrap_or(2.9);
        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_frame(self.desired_bin);
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = base_px * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "INDI camera not connected",
            "INDI Kamera nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI camera not connected",
                "INDI Kamera nicht verbunden"
            ))
        })?;
        let Some((ref prop, ref elem)) = self.gain_prop else {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "INDI camera '{}' has no gain property.",
                "INDI-Kamera '{}' bietet keine Gain-Property an.",
                self.device
            )));
        };
        let clamped = if let Some(ref info) = self.info {
            match (info.gain_min, info.gain_max) {
                (Some(lo), Some(hi)) => gain.clamp(lo, hi),
                _ => gain,
            }
        } else {
            gain
        };
        sess.send_numbers(&self.device, prop, &[(elem.as_str(), clamped as f64)])?;
        if let Some(info) = self.info.as_mut() {
            info.gain = Some(clamped);
        }
        Ok(Some(clamped))
    }

    fn read_temperature(&mut self) -> Option<f64> {
        let t = self.session.as_ref()?.get_number(
            &self.device,
            "CCD_TEMPERATURE",
            "CCD_TEMPERATURE_VALUE",
        );
        if let Some(info) = self.info.as_mut() {
            info.sensor_temp_c = t;
        }
        t
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI camera not connected",
                "INDI Kamera nicht verbunden"
            ))
        })?;

        let prev_seq = sess.current_blob_seq();
        let t_start = Instant::now();
        sess.send_numbers(
            &self.device,
            "CCD_EXPOSURE",
            &[("CCD_EXPOSURE_VALUE", exposure_s)],
        )?;

        let blob = sess.wait_for_blob(
            &self.device,
            "CCD1",
            prev_seq,
            Duration::from_secs_f64(exposure_s + 20.0),
        )?;
        let total_ms = t_start.elapsed().as_secs_f32() * 1000.0;
        let readout_ms = (total_ms - (exposure_s as f32 * 1000.0)).max(0.5);

        let (width, height, pixels) = decode_indi_blob_to_frame(&blob.bytes, &blob.format)?;
        let max_adu = self.info.as_ref().map(|i| i.max_adu).unwrap_or(65535);

        Ok(CameraFrame {
            frame_id,
            width,
            height,
            max_adu,
            pixels,
            exposure_s,
            readout_ms,
            captured_at: Instant::now(),
        })
    }
}

fn send_indi_pulse(
    sess: &IndiSession,
    device: &str,
    direction: u8,
    duration_ms: u32,
) -> Result<()> {
    let ms = duration_ms as f64;
    match direction {
        0 => sess.send_numbers(
            device,
            "TELESCOPE_TIMED_GUIDE_NS",
            &[("TIMED_GUIDE_N", ms), ("TIMED_GUIDE_S", 0.0)],
        ),
        1 => sess.send_numbers(
            device,
            "TELESCOPE_TIMED_GUIDE_NS",
            &[("TIMED_GUIDE_N", 0.0), ("TIMED_GUIDE_S", ms)],
        ),
        2 => sess.send_numbers(
            device,
            "TELESCOPE_TIMED_GUIDE_WE",
            &[("TIMED_GUIDE_E", ms), ("TIMED_GUIDE_W", 0.0)],
        ),
        3 => sess.send_numbers(
            device,
            "TELESCOPE_TIMED_GUIDE_WE",
            &[("TIMED_GUIDE_E", 0.0), ("TIMED_GUIDE_W", ms)],
        ),
        _ => Err(anyhow!(crate::ui::i18n::l10n!(
            "Invalid pulse guide direction: {direction}",
            "Ungültige PulseGuide-Richtung: {direction}",
            direction = direction,
        ))),
    }
}

// ==============================================================================
// INDI TELESCOPE MOUNT BACKEND (EQMOD, ZWO AM5, LX200, CELESTRON, SIMULATOR)
// ==============================================================================

pub struct IndiMount {
    host: String,
    port: u16,
    device: String,
    session: Option<IndiSession>,
}

impl IndiMount {
    pub fn new(host: String, port: u16, device: String) -> Self {
        Self {
            host,
            port,
            device: device.trim().to_string(),
            session: None,
        }
    }
}

/// Berechnet näherungsweise die lokale Sternzeit (LST in Stunden) aus UTC + geografischer Länge.
fn approx_local_sidereal_time_hours(lon_deg: f64) -> f64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    // Julian Date ab Unix-Epoche (1970-01-01 00:00:00 UTC = JD 2440587.5)
    let jd = 2440587.5 + secs / 86400.0;
    let d = jd - 2451545.0; // Tage seit J2000.0
    let gmst_deg = (280.46061837 + 360.98564736629 * d).rem_euclid(360.0);
    ((gmst_deg + lon_deg).rem_euclid(360.0)) / 15.0
}

impl MountBackend for IndiMount {
    fn connect(&mut self) -> Result<MountState> {
        if self.device.is_empty() {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Please enter an INDI mount name first or click 'Scan'.",
                "Bitte zuerst einen INDI-Montierungsnamen angeben oder 'Scannen' klicken."
            )));
        }

        let sess = IndiSession::connect(&self.host, self.port, 2500)?;
        sess.request_properties(Some(&self.device))?;
        sess.ensure_connected(&self.device, Duration::from_secs(5))?;
        let _ = sess.wait_for_prop(&self.device, "EQUATORIAL_EOD_COORD", Duration::from_secs(2));
        let _ = sess.wait_for_prop(
            &self.device,
            "TELESCOPE_PIER_SIDE",
            Duration::from_millis(250),
        );
        let _ = sess.wait_for_prop(&self.device, "GUIDE_RATE", Duration::from_millis(150));

        let can_pg = sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_NS")
            || sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_WE");

        // INDI GUIDE_RATE ist meist ein Faktor der Siderischen Rate (z.B. 0.5 -> 7.52 "/s)
        let gr_ra = sess
            .get_number(&self.device, "GUIDE_RATE", "GUIDE_RATE_WE")
            .map(|r| if r <= 2.5 { r * 15.041067 } else { r })
            .filter(|v| *v > 0.1 && *v < 60.0);
        let gr_dec = sess
            .get_number(&self.device, "GUIDE_RATE", "GUIDE_RATE_NS")
            .map(|r| if r <= 2.5 { r * 15.041067 } else { r })
            .filter(|v| *v > 0.1 && *v < 60.0);

        self.session = Some(sess);
        let mut st = MountState {
            connected: true,
            name: self.device.clone(),
            driver_label: format!("INDI @ {}:{}", self.host, self.port),
            can_pulse_guide: can_pg,
            guide_rate_ra_as_s: gr_ra,
            guide_rate_dec_as_s: gr_dec,
            ..MountState::default()
        };
        let _ = self.poll_state(&mut st);
        Ok(st)
    }

    fn disconnect(&mut self) {
        self.session = None;
    }

    fn poll_state(&mut self, state: &mut MountState) -> Result<()> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI mount not connected",
                "INDI Montierung nicht verbunden"
            ))
        })?;

        if let Some(eq) = sess
            .get_number_prop(&self.device, "EQUATORIAL_EOD_COORD")
            .or_else(|| sess.get_number_prop(&self.device, "EQUATORIAL_COORD"))
        {
            if let Some(&ra) = eq.values.get("RA") {
                state.ra_hours = ra;
            }
            if let Some(&dec) = eq.values.get("DEC") {
                state.dec_deg = dec;
            }
            state.slewing = eq.state.eq_ignore_ascii_case("Busy");
        }

        if let Some(east) = sess.get_switch(&self.device, "TELESCOPE_PIER_SIDE", "PIER_EAST") {
            state.side_of_pier = if east { 0 } else { 1 };
        } else if let Some(west) = sess.get_switch(&self.device, "TELESCOPE_PIER_SIDE", "PIER_WEST")
        {
            state.side_of_pier = if west { 1 } else { 0 };
        }

        if let Some(trk) = sess.get_switch(&self.device, "TELESCOPE_TRACK_STATE", "TRACK_ON") {
            state.tracking = trk;
        }
        if let Some(parked) = sess.get_switch(&self.device, "TELESCOPE_PARK", "PARK") {
            state.at_park = parked;
        }
        if sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_NS")
            || sess.has_prop(&self.device, "TELESCOPE_TIMED_GUIDE_WE")
        {
            state.can_pulse_guide = true;
        }
        if let Some(gr) = sess
            .get_number(&self.device, "GUIDE_RATE", "GUIDE_RATE_WE")
            .map(|r| if r <= 2.5 { r * 15.041067 } else { r })
            .filter(|v| *v > 0.1 && *v < 60.0)
        {
            state.guide_rate_ra_as_s = Some(gr);
        }
        if let Some(gr) = sess
            .get_number(&self.device, "GUIDE_RATE", "GUIDE_RATE_NS")
            .map(|r| if r <= 2.5 { r * 15.041067 } else { r })
            .filter(|v| *v > 0.1 && *v < 60.0)
        {
            state.guide_rate_dec_as_s = Some(gr);
        }

        let ns_busy = sess
            .get_number_prop(&self.device, "TELESCOPE_TIMED_GUIDE_NS")
            .map(|p| p.state.eq_ignore_ascii_case("Busy"))
            .unwrap_or(false);
        let we_busy = sess
            .get_number_prop(&self.device, "TELESCOPE_TIMED_GUIDE_WE")
            .map(|p| p.state.eq_ignore_ascii_case("Busy"))
            .unwrap_or(false);
        state.is_pulse_guiding = ns_busy || we_busy;

        if let Some(lat) = sess
            .get_number(&self.device, "GEOGRAPHIC_COORD", "LAT")
            .filter(|v| v.abs() <= 90.0)
        {
            state.site_latitude_deg = Some(lat);
        }
        let lon = sess
            .get_number(&self.device, "GEOGRAPHIC_COORD", "LONG")
            .unwrap_or(10.0);
        state.sidereal_time_h = approx_local_sidereal_time_hours(lon);
        Ok(())
    }

    fn pulse_guide(
        &mut self,
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
    ) -> Result<()> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI mount not connected",
                "INDI Montierung nicht verbunden"
            ))
        })?;
        if let Some(d) = ra_dir {
            if ra_ms > 0 {
                send_indi_pulse(sess, &self.device, d, ra_ms)?;
            }
        }
        if let Some(d) = dec_dir {
            if dec_ms > 0 {
                send_indi_pulse(sess, &self.device, d, dec_ms)?;
            }
        }
        Ok(())
    }

    fn slew_to(&mut self, ra_hours: f64, dec_deg: f64) -> Result<()> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI mount not connected",
                "INDI Montierung nicht verbunden"
            ))
        })?;
        if sess.has_prop(&self.device, "ON_COORD_SET") {
            let _ = sess.send_switch(&self.device, "ON_COORD_SET", &[("TRACK", true)]);
        }
        sess.send_numbers(
            &self.device,
            "EQUATORIAL_EOD_COORD",
            &[
                ("RA", ra_hours.rem_euclid(24.0)),
                ("DEC", dec_deg.clamp(-89.9, 89.9)),
            ],
        )
    }

    fn trigger_meridian_flip(&mut self, state: &MountState) -> Result<()> {
        // Unter INDI wird ein Meridian-Flip typischerweise durch Slew zur aktuellen RA/Dec
        // nach Meridiandurchgang ausgelöst.
        self.slew_to(state.ra_hours, state.dec_deg)
    }

    fn set_tracking(&mut self, on: bool) -> Result<()> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI mount not connected",
                "INDI Montierung nicht verbunden"
            ))
        })?;
        sess.send_switch(
            &self.device,
            "TELESCOPE_TRACK_STATE",
            &[("TRACK_ON", on), ("TRACK_OFF", !on)],
        )
    }

    fn abort_slew(&mut self) -> Result<()> {
        let sess = self.session.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "INDI mount not connected",
                "INDI Montierung nicht verbunden"
            ))
        })?;
        sess.send_switch(&self.device, "TELESCOPE_ABORT_MOTION", &[("ABORT", true)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    fn make_fits_header(cards: &[&str]) -> Vec<u8> {
        let mut hdr = vec![b' '; 2880];
        for (i, c) in cards.iter().enumerate() {
            let b = c.as_bytes();
            let len = b.len().min(80);
            hdr[i * 80..i * 80 + len].copy_from_slice(&b[..len]);
        }
        hdr
    }

    #[test]
    fn fits_parser_handles_16bit_bzero_and_zlib_blob() {
        let mut fits = make_fits_header(&[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    2",
            "NAXIS2  =                    2",
            "BZERO   =              32768.0",
            "BSCALE  =                  1.0",
            "END",
        ]);
        // FITS unsigned 16-bit mit BZERO=32768: -32768 -> 0, -31768 -> 1000, 0 -> 32768, 32767 -> 65535
        for v in [-32768i16, -31768, 0, 32767] {
            fits.extend_from_slice(&v.to_be_bytes());
        }

        let (w, h, px) = parse_fits_image(&fits).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, vec![0, 1000, 32768, 65535]);

        // Auch als .fits.z Zlib-BLOB dekodierbar
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&fits).unwrap();
        let compressed = enc.finish().unwrap();
        let (zw, zh, zpx) = decode_indi_blob_to_frame(&compressed, ".fits.z").unwrap();
        assert_eq!((zw, zh), (2, 2));
        assert_eq!(zpx, px);
    }

    #[test]
    fn indi_xml_stream_handles_chunked_packets_and_blobs() {
        let cache = Arc::new((Mutex::new(IndiCache::default()), Condvar::new()));
        let b64 = BASE64.encode(b"HELLO");
        let full = format!(
            "<defNumberVector device='ZWO CCD' name='CCD_INFO' state='Ok'>\
             <defNumber name='CCD_MAX_X'>1280</defNumber>\
             <defNumber name='CCD_MAX_Y'>960</defNumber>\
             </defNumberVector>\
             <setBLOBVector device='ZWO CCD' name='CCD1' state='Ok'>\
             <oneBLOB name='CCD1' format='.fits'>{b64}</oneBLOB>\
             </setBLOBVector>"
        );
        // Simuliere zerstückelte TCP-Pakete
        let mut buf = Vec::new();
        for chunk in full.as_bytes().chunks(19) {
            buf.extend_from_slice(chunk);
            drain_complete_xml_elements(&mut buf, &cache);
        }
        assert!(buf.is_empty());
        let g = cache.0.lock().unwrap();
        let info = g
            .numbers
            .get(&("ZWO CCD".into(), "CCD_INFO".into()))
            .unwrap();
        assert_eq!(info.values.get("CCD_MAX_X"), Some(&1280.0));
        let blob = g.blobs.get(&("ZWO CCD".into(), "CCD1".into())).unwrap();
        assert_eq!(blob.bytes, b"HELLO");
        assert_eq!(blob.format, ".fits");
    }

    #[test]
    fn indi_camera_and_mount_end_to_end_over_tcp() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        // FITS-Testbild 4x4 (BITPIX=16, BZERO=32768)
        let mut fits = make_fits_header(&[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    4",
            "BZERO   =              32768.0",
            "BSCALE  =                  1.0",
            "END",
        ]);
        for i in 0..16i16 {
            let val: i16 = -32768 + i * 100;
            fits.extend_from_slice(&val.to_be_bytes());
        }
        let fits_b64 = BASE64.encode(&fits);

        // Mini-INDI-Server für Kamera + Montierung (2 Client-Verbindungen)
        let srv = thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let b64_clone = fits_b64.clone();
                thread::spawn(move || {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(50)));
                    let init_xml = "\
<defSwitchVector device='SimCam' name='CONNECTION' state='Ok'><defSwitch name='CONNECT'>On</defSwitch><defSwitch name='DISCONNECT'>Off</defSwitch></defSwitchVector>\
<defNumberVector device='SimCam' name='CCD_INFO' state='Ok'><defNumber name='CCD_MAX_X'>4</defNumber><defNumber name='CCD_MAX_Y'>4</defNumber><defNumber name='CCD_PIXEL_SIZE'>2.9</defNumber><defNumber name='CCD_BITSPERPIXEL'>16</defNumber></defNumberVector>\
<defNumberVector device='SimCam' name='CCD_EXPOSURE' state='Idle'><defNumber name='CCD_EXPOSURE_VALUE'>0</defNumber></defNumberVector>\
<defBLOBVector device='SimCam' name='CCD1' state='Idle'><defBLOB name='CCD1'/></defBLOBVector>\
<defNumberVector device='SimCam' name='TELESCOPE_TIMED_GUIDE_NS' state='Idle'><defNumber name='TIMED_GUIDE_N'>0</defNumber><defNumber name='TIMED_GUIDE_S'>0</defNumber></defNumberVector>\
<defSwitchVector device='SimMount' name='CONNECTION' state='Ok'><defSwitch name='CONNECT'>On</defSwitch><defSwitch name='DISCONNECT'>Off</defSwitch></defSwitchVector>\
<defNumberVector device='SimMount' name='EQUATORIAL_EOD_COORD' state='Ok'><defNumber name='RA'>6.5</defNumber><defNumber name='DEC'>22.5</defNumber></defNumberVector>\
<defSwitchVector device='SimMount' name='TELESCOPE_PIER_SIDE' state='Ok'><defSwitch name='PIER_EAST'>Off</defSwitch><defSwitch name='PIER_WEST'>On</defSwitch></defSwitchVector>\
<defNumberVector device='SimMount' name='GUIDE_RATE' state='Ok'><defNumber name='GUIDE_RATE_WE'>0.5</defNumber><defNumber name='GUIDE_RATE_NS'>0.5</defNumber></defNumberVector>\
<defNumberVector device='SimMount' name='TELESCOPE_TIMED_GUIDE_WE' state='Idle'><defNumber name='TIMED_GUIDE_E'>0</defNumber><defNumber name='TIMED_GUIDE_W'>0</defNumber></defNumberVector>\n";
                    let mut buf = [0u8; 4096];
                    let mut sent_init = false;
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while Instant::now() < deadline {
                        match s.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let txt = String::from_utf8_lossy(&buf[..n]);
                                if txt.contains("getProperties") && !sent_init {
                                    let _ = s.write_all(init_xml.as_bytes());
                                    sent_init = true;
                                }
                                if txt.contains("CCD_EXPOSURE") {
                                    let blob_xml = format!(
                                        "<setBLOBVector device='SimCam' name='CCD1' state='Ok'><oneBLOB name='CCD1' format='.fits'>{b64_clone}</oneBLOB></setBLOBVector>\n"
                                    );
                                    let _ = s.write_all(blob_xml.as_bytes());
                                }
                            }
                            Err(_) => {}
                        }
                    }
                });
            }
        });

        let mut cam = IndiCamera::new("127.0.0.1".into(), port, "SimCam".into(), 1, None);
        let info = cam.connect().unwrap();
        assert_eq!((info.width, info.height), (4, 4));
        assert!(info.can_pulse_guide);
        let frame = cam.capture_frame(1, 0.05).unwrap();
        assert_eq!((frame.width, frame.height), (4, 4));
        assert_eq!(frame.pixels[0], 0);
        assert_eq!(frame.pixels[5], 500);
        cam.pulse_guide(0, 100).unwrap();
        cam.disconnect();

        let mut mnt = IndiMount::new("127.0.0.1".into(), port, "SimMount".into());
        let st = mnt.connect().unwrap();
        assert!(st.connected);
        assert!((st.ra_hours - 6.5).abs() < 1e-6);
        assert!((st.dec_deg - 22.5).abs() < 1e-6);
        assert_eq!(st.side_of_pier, 1);
        assert!(st.guide_rate_ra_as_s.unwrap() > 7.0);
        mnt.pulse_guide(Some(2), 120, Some(0), 80).unwrap();
        mnt.disconnect();

        let _ = srv.join();
    }
}
