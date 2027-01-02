#![cfg(target_os = "linux")]

use crate::tv::{compute_calibrated_viewport, TvBackend};
use protocol::DisplayCalibration;
use std::fs::{File, OpenOptions};
use std::mem::size_of;
use std::os::fd::AsRawFd;

// Linux generic ioctl encoding macros (identical on aarch64 & x86_64).
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const DRM_IOCTL_BASE: u32 = b'd' as u32;

const fn iowr<T>(nr: u32) -> libc::c_ulong {
    let dir = IOC_READ | IOC_WRITE;
    let size = size_of::<T>() as u32;
    ((dir << 30) | (size << 16) | (DRM_IOCTL_BASE << 8) | nr) as libc::c_ulong
}

const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = iowr::<DrmModeCardRes>(0xA0);
const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = iowr::<DrmModeCrtc>(0xA1);
const DRM_IOCTL_MODE_SETCRTC: libc::c_ulong = iowr::<DrmModeCrtc>(0xA2);
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = iowr::<DrmModeGetEncoder>(0xA6);
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = iowr::<DrmModeGetConnector>(0xA7);
const DRM_IOCTL_MODE_GETPROPERTY: libc::c_ulong = iowr::<DrmModeGetProperty>(0xAA);
const DRM_IOCTL_MODE_SETPROPERTY: libc::c_ulong = iowr::<DrmModeConnectorSetProperty>(0xAB);
const DRM_IOCTL_MODE_ADDFB: libc::c_ulong = iowr::<DrmModeFbCmd>(0xAE);
const DRM_IOCTL_MODE_RMFB: libc::c_ulong = iowr::<u32>(0xAF);
const DRM_IOCTL_MODE_PAGE_FLIP: libc::c_ulong = iowr::<DrmModeCrtcPageFlip>(0xB0);
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = iowr::<DrmModeCreateDumb>(0xB2);
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = iowr::<DrmModeMapDumb>(0xB3);
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = iowr::<DrmModeDestroyDumb>(0xB4);

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_DPMS_ON: u64 = 0;
const DRM_MODE_DPMS_OFF: u64 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeDestroyDumb {
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeFbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCrtcPageFlip {
    crtc_id: u32,
    fb_id: u32,
    flags: u32,
    reserved: u32,
    user_data: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetProperty {
    values_ptr: u64,
    enum_blob_ptr: u64,
    prop_id: u32,
    flags: u32,
    name: [u8; 32],
    count_values: u32,
    count_enum_blobs: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeConnectorSetProperty {
    value: u64,
    prop_id: u32,
    connector_id: u32,
}

fn drm_ioctl<T>(fd: libc::c_int, req: libc::c_ulong, data: &mut T) -> Result<(), String> {
    let rc = unsafe { libc::ioctl(fd, req, data as *mut T) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        Err(format!("DRM ioctl 0x{:x} failed: {}", req, err))
    } else {
        Ok(())
    }
}

struct DumbBuffer {
    fb_id: u32,
    handle: u32,
    width: u32,
    height: u32,
    pitch: u32,
    size: usize,
    map: *mut u8,
}

impl DumbBuffer {
    fn create(fd: libc::c_int, width: u32, height: u32) -> Result<Self, String> {
        let mut create = DrmModeCreateDumb {
            width,
            height,
            bpp: 32,
            ..Default::default()
        };
        drm_ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &mut create)?;

        let mut fb = DrmModeFbCmd {
            width,
            height,
            pitch: create.pitch,
            bpp: 32,
            depth: 24,
            handle: create.handle,
            ..Default::default()
        };
        if let Err(e) = drm_ioctl(fd, DRM_IOCTL_MODE_ADDFB, &mut fb) {
            let mut destroy = DrmModeDestroyDumb {
                handle: create.handle,
            };
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
            return Err(e);
        }

        let mut map_req = DrmModeMapDumb {
            handle: create.handle,
            ..Default::default()
        };
        drm_ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &mut map_req)?;

        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                create.size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                map_req.offset as libc::off_t,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(format!(
                "DRM dumb buffer mmap failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        Ok(Self {
            fb_id: fb.fb_id,
            handle: create.handle,
            width,
            height,
            pitch: create.pitch,
            size: create.size as usize,
            map: map as *mut u8,
        })
    }

    fn destroy(&mut self, fd: libc::c_int) {
        if !self.map.is_null() {
            unsafe {
                libc::munmap(self.map as *mut libc::c_void, self.size);
            }
            self.map = std::ptr::null_mut();
        }
        let mut fb_id = self.fb_id;
        let _ = drm_ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut fb_id);
        let mut destroy = DrmModeDestroyDumb {
            handle: self.handle,
        };
        let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
    }
}

/// Direct Linux DRM/KMS double-buffered dumb-buffer backend (zero X11/Wayland).
pub struct DrmBackend {
    file: File,
    connector_id: u32,
    crtc_id: u32,
    dpms_prop_id: Option<u32>,
    mode: DrmModeModeInfo,
    saved_crtc: DrmModeCrtc,
    buffers: [DumbBuffer; 2],
    front: usize,
    initialized_crtc: bool,
    restore_on_drop: bool,
    x_lut: Vec<usize>,
}

unsafe impl Send for DrmBackend {}

impl DrmBackend {
    pub fn open(explicit_path: Option<&str>) -> Result<Self, String> {
        let candidates: Vec<String> = match explicit_path {
            Some(p) => vec![p.to_string()],
            None => vec![
                "/dev/dri/card0".into(),
                "/dev/dri/card1".into(),
                "/dev/dri/card2".into(),
            ],
        };

        let mut last_err = String::from("no /dev/dri/card* devices found");
        for path in candidates {
            match Self::try_open_card(&path) {
                Ok(backend) => return Ok(backend),
                Err(e) => last_err = format!("{}: {}", path, e),
            }
        }
        Err(last_err)
    }

    /// One-shot HDMI power-off used when booting directly into `--standby` mode
    /// on Raspberry Pi so the TV enters sleep immediately without spinning a TV thread.
    pub fn power_off_standby(explicit_path: Option<&str>) {
        match Self::open(explicit_path) {
            Ok(mut backend) => {
                backend.power_off();
                tracing::info!("Standby mode: HDMI display powered off (DPMS/CRTC disabled)");
            }
            Err(err) => {
                tracing::debug!("Standby HDMI power-off skipped ({})", err);
            }
        }
    }

    fn set_dpms(&self, state: u64) {
        if let Some(prop_id) = self.dpms_prop_id {
            let mut req = DrmModeConnectorSetProperty {
                value: state,
                prop_id,
                connector_id: self.connector_id,
            };
            let _ = drm_ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_SETPROPERTY, &mut req);
        }
    }

    fn disable_crtc(&self) {
        let mut crtc = DrmModeCrtc {
            set_connectors_ptr: 0,
            count_connectors: 0,
            crtc_id: self.crtc_id,
            fb_id: 0,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 0,
            mode: DrmModeModeInfo::default(),
        };
        let _ = drm_ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_SETCRTC, &mut crtc);
    }

    fn try_open_card(path: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("open failed: {}", e))?;
        let fd = file.as_raw_fd();

        // Query card resources (2-pass UAPI pattern)
        let mut res = DrmModeCardRes::default();
        drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;
        if res.count_connectors == 0 || res.count_crtcs == 0 {
            return Err("DRM card exposes no KMS connectors/CRTCs".into());
        }

        let mut fbs = vec![0u32; res.count_fbs.max(1) as usize];
        let mut crtcs = vec![0u32; res.count_crtcs as usize];
        let mut connectors = vec![0u32; res.count_connectors as usize];
        let mut encoders = vec![0u32; res.count_encoders.max(1) as usize];
        res.fb_id_ptr = fbs.as_mut_ptr() as u64;
        res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
        res.connector_id_ptr = connectors.as_mut_ptr() as u64;
        res.encoder_id_ptr = encoders.as_mut_ptr() as u64;
        drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;

        // Pick first connected connector with at least one display mode.
        let mut chosen_conn = None;
        let mut chosen_mode = None;
        let mut chosen_enc_id = 0u32;
        let mut dpms_prop_id = None;

        for &conn_id in &connectors {
            let mut conn = DrmModeGetConnector {
                connector_id: conn_id,
                ..Default::default()
            };
            if drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn).is_err() {
                continue;
            }
            if conn.connection != DRM_MODE_CONNECTED || conn.count_modes == 0 {
                continue;
            }

            let mut modes = vec![DrmModeModeInfo::default(); conn.count_modes as usize];
            let mut encs = vec![0u32; conn.count_encoders.max(1) as usize];
            let mut props = vec![0u32; conn.count_props.max(1) as usize];
            let mut prop_vals = vec![0u64; conn.count_props.max(1) as usize];
            conn.modes_ptr = modes.as_mut_ptr() as u64;
            conn.encoders_ptr = encs.as_mut_ptr() as u64;
            conn.props_ptr = props.as_mut_ptr() as u64;
            conn.prop_values_ptr = prop_vals.as_mut_ptr() as u64;
            drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn)?;

            // Locate connector DPMS property for HDMI power on/off
            for &pid in props.iter().take(conn.count_props as usize) {
                let mut prop = DrmModeGetProperty {
                    prop_id: pid,
                    ..Default::default()
                };
                if drm_ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &mut prop).is_ok() {
                    let end = prop
                        .name
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(prop.name.len());
                    if &prop.name[..end] == b"DPMS" {
                        dpms_prop_id = Some(pid);
                        break;
                    }
                }
            }

            // Prefer 1280x720 mode if advertised, otherwise preferred first mode.
            let mode = modes
                .iter()
                .copied()
                .find(|m| m.hdisplay == 1280 && m.vdisplay == 720)
                .unwrap_or(modes[0]);
            chosen_conn = Some(conn_id);
            chosen_mode = Some(mode);
            chosen_enc_id = if conn.encoder_id != 0 {
                conn.encoder_id
            } else {
                encs[0]
            };
            break;
        }

        let connector_id = chosen_conn.ok_or("no connected HDMI/display connector found")?;
        let mode = chosen_mode.unwrap();

        // Resolve CRTC from encoder
        let mut crtc_id = crtcs[0];
        if chosen_enc_id != 0 {
            let mut enc = DrmModeGetEncoder {
                encoder_id: chosen_enc_id,
                ..Default::default()
            };
            if drm_ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut enc).is_ok() {
                if enc.crtc_id != 0 {
                    crtc_id = enc.crtc_id;
                } else {
                    for (idx, &cid) in crtcs.iter().enumerate() {
                        if (enc.possible_crtcs & (1 << idx)) != 0 {
                            crtc_id = cid;
                            break;
                        }
                    }
                }
            }
        }

        let mut saved_crtc = DrmModeCrtc {
            crtc_id,
            ..Default::default()
        };
        let _ = drm_ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut saved_crtc);

        let w = mode.hdisplay as u32;
        let h = mode.vdisplay as u32;
        let b0 = DumbBuffer::create(fd, w, h)?;
        let b1 = DumbBuffer::create(fd, w, h)?;

        tracing::info!(
            "DRM/KMS initialized on {} (connector={}, crtc={}, mode={}x{}@{}Hz)",
            path,
            connector_id,
            crtc_id,
            w,
            h,
            mode.vrefresh
        );

        Ok(Self {
            file,
            connector_id,
            crtc_id,
            dpms_prop_id,
            mode,
            saved_crtc,
            buffers: [b0, b1],
            front: 0,
            initialized_crtc: false,
            restore_on_drop: true,
            x_lut: Vec::with_capacity(w as usize),
        })
    }
}

impl TvBackend for DrmBackend {
    fn name(&self) -> &'static str {
        "drm-kms"
    }

    fn present_xrgb8888(
        &mut self,
        src_w: usize,
        src_h: usize,
        pixels: &[u32],
        calibration: DisplayCalibration,
    ) -> Result<(), String> {
        let back_idx = 1 - self.front;
        let buf = &self.buffers[back_idx];
        let dst_w = buf.width as usize;
        let dst_h = buf.height as usize;
        let pitch_u32 = (buf.pitch as usize) / 4;
        let cal = calibration.clamped();
        let (ml, mt, inner_w, inner_h) = compute_calibrated_viewport(dst_w, dst_h, cal);
        if inner_w == 0 || inner_h == 0 || src_w == 0 || src_h == 0 {
            return Ok(());
        }

        // Precompute horizontal source pixel LUT so inner loop avoids integer division.
        self.x_lut.clear();
        self.x_lut.reserve(inner_w);
        for dx in 0..inner_w {
            self.x_lut.push(dx * src_w / inner_w);
        }

        // Scale logical 1280x720 canvas into the calibrated safe-area inside the HDMI framebuffer.
        unsafe {
            let dst = std::slice::from_raw_parts_mut(buf.map as *mut u32, pitch_u32 * dst_h);
            if cal.is_zero() && dst_w == src_w && dst_h == src_h {
                for y in 0..dst_h {
                    let s_off = y * src_w;
                    let d_off = y * pitch_u32;
                    dst[d_off..d_off + dst_w].copy_from_slice(&pixels[s_off..s_off + src_w]);
                }
            } else {
                // Fill top overscan border
                for dy in 0..mt {
                    let d_row = dy * pitch_u32;
                    dst[d_row..d_row + dst_w].fill(0);
                }
                // Active calibrated region with black left/right borders
                let mr_start = ml + inner_w;
                for iy in 0..inner_h {
                    let dy = mt + iy;
                    let sy = iy * src_h / inner_h;
                    let s_row = sy * src_w;
                    let d_row = dy * pitch_u32;
                    if ml > 0 {
                        dst[d_row..d_row + ml].fill(0);
                    }
                    for (dx, &sx) in self.x_lut.iter().enumerate() {
                        dst[d_row + ml + dx] = pixels[s_row + sx];
                    }
                    if mr_start < dst_w {
                        dst[d_row + mr_start..d_row + dst_w].fill(0);
                    }
                }
                // Fill bottom overscan border
                for dy in (mt + inner_h)..dst_h {
                    let d_row = dy * pitch_u32;
                    dst[d_row..d_row + dst_w].fill(0);
                }
            }
        }

        let fd = self.file.as_raw_fd();
        let fb_id = self.buffers[back_idx].fb_id;

        if !self.initialized_crtc {
            self.set_dpms(DRM_MODE_DPMS_ON);
            let mut conn_id = self.connector_id;
            let mut crtc = DrmModeCrtc {
                set_connectors_ptr: &mut conn_id as *mut u32 as u64,
                count_connectors: 1,
                crtc_id: self.crtc_id,
                fb_id,
                x: 0,
                y: 0,
                gamma_size: 0,
                mode_valid: 1,
                mode: self.mode,
            };
            drm_ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &mut crtc)?;
            self.initialized_crtc = true;
        } else {
            let mut flip = DrmModeCrtcPageFlip {
                crtc_id: self.crtc_id,
                fb_id,
                flags: 0,
                reserved: 0,
                user_data: 0,
            };
            // Fall back to SETCRTC if driver rejects non-event PAGE_FLIP.
            if drm_ioctl(fd, DRM_IOCTL_MODE_PAGE_FLIP, &mut flip).is_err() {
                let mut conn_id = self.connector_id;
                let mut crtc = DrmModeCrtc {
                    set_connectors_ptr: &mut conn_id as *mut u32 as u64,
                    count_connectors: 1,
                    crtc_id: self.crtc_id,
                    fb_id,
                    x: 0,
                    y: 0,
                    gamma_size: 0,
                    mode_valid: 1,
                    mode: self.mode,
                };
                drm_ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &mut crtc)?;
            }
        }

        self.front = back_idx;
        Ok(())
    }

    fn power_off(&mut self) {
        self.set_dpms(DRM_MODE_DPMS_OFF);
        self.disable_crtc();
        self.restore_on_drop = false;
        self.initialized_crtc = false;
    }
}

impl Drop for DrmBackend {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        if self.restore_on_drop && self.initialized_crtc && self.saved_crtc.mode_valid != 0 {
            self.set_dpms(DRM_MODE_DPMS_ON);
            let mut conn_id = self.connector_id;
            let mut restore = self.saved_crtc;
            restore.set_connectors_ptr = &mut conn_id as *mut u32 as u64;
            restore.count_connectors = 1;
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &mut restore);
        }
        self.buffers[0].destroy(fd);
        self.buffers[1].destroy(fd);
    }
}
