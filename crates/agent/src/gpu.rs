//! GPU load and memory, per OS.
//!
//! - Windows: the "GPU Engine" / "GPU Adapter Memory" performance counters (what Task Manager
//!   uses) for every vendor, with adapter names from DXGI. Unlike vendor tools this doesn't wake
//!   a sleeping laptop dGPU. Temperatures come from the kernel graphics interface (D3DKMT
//!   adapter performance data, also what Task Manager shows) where the driver reports them.
//!   Also the ACPI thermal zones (motherboard / CPU area), which need no admin rights.
//! - Linux: NVIDIA through NVML (loaded at runtime if the driver is installed), AMD through sysfs.
//! - macOS: `ioreg`'s IOAccelerator performance statistics.

use wsm_protocol::{GpuStats, TempReading};

pub struct GpuMonitor {
    #[cfg(windows)]
    win: Option<win::Counters>,
    #[cfg(windows)]
    zones: Option<win::ThermalZones>,
    #[cfg(target_os = "linux")]
    nvml: Option<nvml_wrapper::Nvml>,
}

impl GpuMonitor {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            win: win::Counters::new().inspect_err(|e| tracing::info!("GPU counters unavailable: {e}")).ok(),
            #[cfg(windows)]
            zones: win::ThermalZones::new().inspect_err(|e| tracing::info!("thermal zones unavailable: {e}")).ok(),
            #[cfg(target_os = "linux")]
            nvml: nvml_wrapper::Nvml::init().ok(),
        }
    }

    /// Extra temperature sensors this OS offers beyond what sysinfo finds (Windows thermal zones).
    pub fn extra_temps(&mut self) -> Vec<TempReading> {
        #[cfg(windows)]
        {
            self.zones.as_mut().map(win::ThermalZones::sample).unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// Blocking but quick (a few ms).
    pub fn sample(&mut self) -> Vec<GpuStats> {
        #[cfg(windows)]
        {
            self.win.as_mut().map(win::Counters::sample).unwrap_or_default()
        }
        #[cfg(target_os = "linux")]
        {
            let mut gpus = self.nvml.as_ref().map(linux::nvidia).unwrap_or_default();
            gpus.extend(linux::amd());
            gpus
        }
        #[cfg(target_os = "macos")]
        {
            mac::sample()
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            Vec::new()
        }
    }
}

/// Pull `luid_0x00000000_0x0000D1E3` out of a counter instance name (uppercased).
#[cfg_attr(not(windows), allow(dead_code))]
fn instance_luid(instance: &str) -> Option<String> {
    let start = instance.find("luid_")? + 5;
    let rest = &instance[start..];
    let end = rest.find("_phys").unwrap_or(rest.len());
    Some(rest[..end].to_ascii_uppercase())
}

/// `engtype_3D` → "3D"
#[cfg_attr(not(windows), allow(dead_code))]
fn instance_engine(instance: &str) -> Option<&str> {
    instance.rfind("engtype_").map(|i| &instance[i + 8..])
}

#[cfg(windows)]
mod win {
    use std::collections::HashMap;

    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTER_PERFDATA, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO,
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo, KMTQAITYPE_ADAPTERPERFDATA,
    };
    use windows_sys::Win32::Foundation::LUID;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    use wsm_protocol::{GpuStats, TempReading};

    use super::{instance_engine, instance_luid};

    struct Adapter {
        name: String,
        luid: String,
        dedicated_bytes: u64,
        /// Kernel graphics handle for reading the temperature (0 if it couldn't be opened).
        kmt: u32,
    }

    impl Drop for Adapter {
        fn drop(&mut self) {
            if self.kmt != 0 {
                // SAFETY: closing a handle we opened.
                unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.kmt }) };
            }
        }
    }

    fn open_kmt(luid: LUID) -> u32 {
        let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
        // SAFETY: valid in/out struct.
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) } == 0 { open.hAdapter } else { 0 }
    }

    /// The GPU temperature in °C, if the driver reports one (WDDM 2.4+; reported in tenths).
    fn temperature(kmt: u32) -> Option<f32> {
        if kmt == 0 {
            return None;
        }
        let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: kmt,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: (&raw mut perf).cast(),
            PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
        };
        // SAFETY: the buffer is a correctly sized, live D3DKMT_ADAPTER_PERFDATA.
        if unsafe { D3DKMTQueryAdapterInfo(&mut query) } != 0 || perf.Temperature == 0 {
            return None;
        }
        let celsius = perf.Temperature as f32 / 10.0;
        (celsius > 0.0 && celsius < 150.0).then_some(celsius)
    }

    pub struct Counters {
        query: PDH_HQUERY,
        engines: PDH_HCOUNTER,
        memory: PDH_HCOUNTER,
        adapters: Vec<Adapter>,
    }

    // SAFETY: the PDH handles are only used through `&mut self`, from one thread at a time.
    unsafe impl Send for Counters {}

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn adapters() -> Vec<Adapter> {
        let mut out = Vec::new();
        // SAFETY: standard DXGI enumeration; COM objects are released when dropped.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue; // Microsoft Basic Render Driver
                }
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let luid = format!("0X{:08X}_0X{:08X}", desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart);
                out.push(Adapter {
                    name: String::from_utf16_lossy(&desc.Description[..len]).trim().to_string(),
                    luid,
                    dedicated_bytes: desc.DedicatedVideoMemory as u64,
                    kmt: open_kmt(LUID { LowPart: desc.AdapterLuid.LowPart, HighPart: desc.AdapterLuid.HighPart }),
                });
            }
        }
        out
    }

    impl Counters {
        pub fn new() -> Result<Self, String> {
            let adapters = adapters();
            if adapters.is_empty() {
                return Err("no GPUs found".into());
            }
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            let mut engines: PDH_HCOUNTER = std::ptr::null_mut();
            let mut memory: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: out-pointers are valid locals; paths are NUL-terminated UTF-16.
            unsafe {
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return Err("PdhOpenQuery failed".into());
                }
                let e = wide(r"\GPU Engine(*)\Utilization Percentage");
                let m = wide(r"\GPU Adapter Memory(*)\Dedicated Usage");
                if PdhAddEnglishCounterW(query, e.as_ptr(), 0, &mut engines) != 0
                    || PdhAddEnglishCounterW(query, m.as_ptr(), 0, &mut memory) != 0
                {
                    PdhCloseQuery(query);
                    return Err("GPU counters not available".into());
                }
                // Utilization is a rate: it needs a first sample to measure from.
                PdhCollectQueryData(query);
            }
            Ok(Self { query, engines, memory, adapters })
        }

        fn read(&self, counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
            read_counter(counter)
        }

        pub fn sample(&mut self) -> Vec<GpuStats> {
            // SAFETY: valid open query.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return Vec::new();
            }
            // Load per adapter = the busiest engine type, summed over the processes using it.
            let mut per_engine: HashMap<(String, String), f64> = HashMap::new();
            for (name, value) in self.read(self.engines) {
                if let (Some(luid), Some(engine)) = (instance_luid(&name), instance_engine(&name)) {
                    *per_engine.entry((luid, engine.to_string())).or_default() += value;
                }
            }
            let mut util: HashMap<String, f64> = HashMap::new();
            for ((luid, _), v) in per_engine {
                let e = util.entry(luid).or_default();
                *e = e.max(v);
            }
            let mut mem: HashMap<String, f64> = HashMap::new();
            for (name, value) in self.read(self.memory) {
                if let Some(luid) = instance_luid(&name) {
                    *mem.entry(luid).or_default() += value;
                }
            }
            self.adapters
                .iter()
                .map(|a| GpuStats {
                    name: a.name.clone(),
                    utilization_percent: Some(util.get(&a.luid).copied().unwrap_or(0.0).clamp(0.0, 100.0) as f32),
                    mem_used_bytes: mem.get(&a.luid).map(|v| *v as u64),
                    mem_total_bytes: (a.dedicated_bytes > 0).then_some(a.dedicated_bytes),
                    temperature_c: temperature(a.kmt),
                })
                .collect()
        }
    }

    impl Drop for Counters {
        fn drop(&mut self) {
            // SAFETY: closing the query we opened.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// ACPI thermal zones ("\\Thermal Zone Information"), readable without admin rights.
    pub struct ThermalZones {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    // SAFETY: as for `Counters`.
    unsafe impl Send for ThermalZones {}

    impl ThermalZones {
        pub fn new() -> Result<Self, String> {
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: out-pointers are valid locals; the path is NUL-terminated UTF-16.
            unsafe {
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return Err("PdhOpenQuery failed".into());
                }
                let path = wide(r"\Thermal Zone Information(*)\High Precision Temperature");
                if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                    PdhCloseQuery(query);
                    return Err("no thermal zone counters".into());
                }
            }
            Ok(Self { query, counter })
        }

        pub fn sample(&mut self) -> Vec<TempReading> {
            // SAFETY: valid open query.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return Vec::new();
            }
            read_counter(self.counter)
                .into_iter()
                .filter_map(|(name, tenths_kelvin)| {
                    let celsius = (tenths_kelvin / 10.0 - 273.15) as f32;
                    // Firmware placeholders read as 0 K or a flat 27.8 °C; skip what can't be real.
                    (celsius > 1.0 && celsius < 150.0).then(|| TempReading { label: zone_label(&name), celsius })
                })
                .collect()
        }
    }

    impl Drop for ThermalZones {
        fn drop(&mut self) {
            // SAFETY: closing the query we opened.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// `\_TZ.CPUZ` → "Thermal zone CPUZ"
    fn zone_label(instance: &str) -> String {
        let short = instance.rsplit(['.', '\\']).next().unwrap_or(instance);
        format!("Thermal zone {short}")
    }

    /// Read a wildcard counter as (instance name, value) pairs.
    fn read_counter(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        let mut size = 0u32;
        let mut count = 0u32;
        // SAFETY: first call sizes the buffer; the second fills a buffer of exactly that size,
        // aligned for PDH_FMT_COUNTERVALUE_ITEM_W. Names point inside that buffer.
        unsafe {
            let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut());
            if status != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let item = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity((size as usize).div_ceil(item));
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, buf.as_mut_ptr()) != 0 {
                return Vec::new();
            }
            let items = std::slice::from_raw_parts(buf.as_ptr(), count as usize);
            items
                .iter()
                .filter(|i| i.FmtValue.CStatus == 0 && !i.szName.is_null())
                .map(|i| {
                    let mut len = 0;
                    while *i.szName.add(len) != 0 {
                        len += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(i.szName, len));
                    (name, i.FmtValue.Anonymous.doubleValue)
                })
                .collect()
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use nvml_wrapper::Nvml;
    use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
    use wsm_protocol::GpuStats;

    pub fn nvidia(nvml: &Nvml) -> Vec<GpuStats> {
        let count = nvml.device_count().unwrap_or(0);
        (0..count)
            .filter_map(|i| nvml.device_by_index(i).ok())
            .map(|d| {
                let mem = d.memory_info().ok();
                GpuStats {
                    name: d.name().unwrap_or_else(|_| "NVIDIA GPU".into()),
                    utilization_percent: d.utilization_rates().ok().map(|u| u.gpu as f32),
                    mem_used_bytes: mem.as_ref().map(|m| m.used),
                    mem_total_bytes: mem.as_ref().map(|m| m.total),
                    temperature_c: d.temperature(TemperatureSensor::Gpu).ok().map(|t| t as f32),
                }
            })
            .collect()
    }

    /// AMD GPUs expose load and VRAM in sysfs.
    pub fn amd() -> Vec<GpuStats> {
        let read = |p: &std::path::Path| std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse::<u64>().ok());
        let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("card") && !n.to_string_lossy().contains('-')))
            .filter_map(|card| {
                let dev = card.join("device");
                let busy = read(&dev.join("gpu_busy_percent"))?;
                Some(GpuStats {
                    name: "AMD GPU".into(),
                    utilization_percent: Some(busy as f32),
                    mem_used_bytes: read(&dev.join("mem_info_vram_used")),
                    mem_total_bytes: read(&dev.join("mem_info_vram_total")),
                    temperature_c: None,
                })
            })
            .collect()
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use wsm_protocol::GpuStats;

    /// Parse `ioreg -r -d 1 -c IOAccelerator` for "Device Utilization %" and the model name.
    pub fn sample() -> Vec<GpuStats> {
        let Ok(out) = std::process::Command::new("ioreg").args(["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"]).output() else {
            return Vec::new();
        };
        super::parse_ioreg(&String::from_utf8_lossy(&out.stdout))
    }
}

/// Split `ioreg` output into one GpuStats per accelerator. Shared so it can be tested anywhere.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_ioreg(text: &str) -> Vec<GpuStats> {
    let number_after = |s: &str, key: &str| -> Option<u64> {
        let i = s.find(key)? + key.len();
        let digits: String = s[i..].chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    text.split("+-o ")
        .filter(|block| block.contains("PerformanceStatistics"))
        .map(|block| {
            let name = block
                .find("\"model\" = \"")
                .map(|i| block[i + 11..].split('"').next().unwrap_or("GPU").to_string())
                .unwrap_or_else(|| block.split_whitespace().next().unwrap_or("GPU").to_string());
            GpuStats {
                name,
                utilization_percent: number_after(block, "\"Device Utilization %\"=").map(|v| v as f32),
                mem_used_bytes: number_after(block, "\"In use system memory\"="),
                mem_total_bytes: None,
                temperature_c: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_instance_names() {
        let n = "pid_1234_luid_0x00000000_0x0000d1e3_phys_0_eng_0_engtype_3D";
        assert_eq!(instance_luid(n).as_deref(), Some("0X00000000_0X0000D1E3"));
        assert_eq!(instance_engine(n), Some("3D"));
        assert_eq!(instance_luid("luid_0x00000000_0x0000F3B7_phys_0").as_deref(), Some("0X00000000_0X0000F3B7"));
    }

    #[test]
    fn ioreg_parsing() {
        let sample = r#"+-o AGXAcceleratorG14X  <class AGXAcceleratorG14X>
    {
      "model" = "Apple M2"
      "PerformanceStatistics" = {"In use system memory"=812345344,"Device Utilization %"=37,"Renderer Utilization %"=30}
    }"#;
        let gpus = parse_ioreg(sample);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "Apple M2");
        assert_eq!(gpus[0].utilization_percent, Some(37.0));
        assert_eq!(gpus[0].mem_used_bytes, Some(812_345_344));
    }

    #[test]
    fn sampling_does_not_panic_here() {
        let mut m = GpuMonitor::new();
        let _ = m.sample();
        std::thread::sleep(std::time::Duration::from_millis(200));
        for g in m.sample() {
            println!("gpu sample: {g:?}");
            assert!(g.utilization_percent.is_none_or(|u| (0.0..=100.0).contains(&u)), "{g:?}");
        }
    }
}
