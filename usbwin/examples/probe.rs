//! 临时探针：直接用 Win32 API 打印磁盘/卷原始数据，与 WMI 结果人工对照。

use std::ffi::c_void;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::IO::DeviceIoControl;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn format_guid(g: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2], g.data4[3], g.data4[4],
        g.data4[5], g.data4[6], g.data4[7]
    )
}

unsafe fn ioctl_out(h: HANDLE, code: u32, out: &mut [u8]) -> bool {
    let mut ret: u32 = 0;
    DeviceIoControl(
        h,
        code,
        std::ptr::null(),
        0,
        out.as_mut_ptr() as *mut c_void,
        out.len() as u32,
        &mut ret,
        std::ptr::null_mut(),
    ) != 0
}

fn main() {
    println!("=== friendly names via SetupAPI ===");
    unsafe {
        let hdev = SetupDiGetClassDevsW(
            &GUID_DEVCLASS_DISKDRIVE,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT,
        );
        if hdev != INVALID_HANDLE_VALUE as isize {
            let mut index = 0u32;
            loop {
                let mut data: SP_DEVINFO_DATA = std::mem::zeroed();
                data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiEnumDeviceInfo(hdev, index, &mut data) == 0 {
                    break;
                }
                index += 1;

                let mut idbuf = [0u16; 512];
                let mut req = 0u32;
                SetupDiGetDeviceInstanceIdW(hdev, &data, idbuf.as_mut_ptr(), 512, &mut req);
                let id = String::from_utf16_lossy(&idbuf[..idbuf.iter().position(|&c| c == 0).unwrap_or(0)]);

                let mut pbuf = [0u16; 512];
                let mut ty = 0u32;
                let ok = SetupDiGetDeviceRegistryPropertyW(
                    hdev,
                    &data,
                    SPDRP_FRIENDLYNAME,
                    &mut ty,
                    pbuf.as_mut_ptr() as *mut u8,
                    (pbuf.len() * 2) as u32,
                    &mut req,
                );
                let name = if ok != 0 {
                    String::from_utf16_lossy(&pbuf[..pbuf.iter().position(|&c| c == 0).unwrap_or(0)])
                } else {
                    format!("<fail err={}>", GetLastError())
                };
                println!("  [{id}] friendly={name:?}");
            }
            SetupDiDestroyDeviceInfoList(hdev);
        } else {
            println!("SetupDiGetClassDevsW failed err={}", GetLastError());
        }
    }

    println!("=== disk interfaces ===");
    let guid = GUID_DEVINTERFACE_DISK;
    let mut len: u32 = 0;
    let cr = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &guid,
            std::ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    println!("size cr={cr} len={len}");
    let mut buf = vec![0u16; len as usize];
    let cr = unsafe {
        CM_Get_Device_Interface_ListW(
            &guid,
            std::ptr::null(),
            buf.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    println!("list cr={cr}");
    let interfaces: Vec<String> = buf
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf16_lossy(s))
        .collect();

    for path in &interfaces {
        println!("IFACE {path}");
        let w = to_wide(path);
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            println!("  open(access=0) failed err={}", unsafe { GetLastError() });
            continue;
        }
        unsafe {
            let mut num = [0u8; 16];
            let ok = ioctl_out(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &mut num);
            let sdn: STORAGE_DEVICE_NUMBER = std::ptr::read_unaligned(num.as_ptr() as *const _);
            println!(
                "  getdevnum ok={ok} type={} number={} part={}",
                sdn.DeviceType, sdn.DeviceNumber, sdn.PartitionNumber
            );

            let q = STORAGE_PROPERTY_QUERY {
                PropertyId: StorageDeviceProperty,
                QueryType: PropertyStandardQuery,
                AdditionalParameters: [0],
            };
            let mut dbuf = vec![0u8; 1024];
            let mut ret = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as *const c_void,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                dbuf.as_mut_ptr() as *mut c_void,
                dbuf.len() as u32,
                &mut ret,
                std::ptr::null_mut(),
            );
            if ok != 0 {
                let d: STORAGE_DEVICE_DESCRIPTOR =
                    std::ptr::read_unaligned(dbuf.as_ptr() as *const _);
                let s = |off: u32| -> String {
                    if off == 0 {
                        String::new()
                    } else {
                        let p = dbuf.as_ptr().add(off as usize) as *const i8;
                        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                };
                println!(
                    "  desc vendor={:?} product={:?} rev={:?} serial={:?} bus={} removable={}",
                    s(d.VendorIdOffset),
                    s(d.ProductIdOffset),
                    s(d.ProductRevisionOffset),
                    s(d.SerialNumberOffset),
                    d.BusType,
                    d.RemovableMedia
                );
            } else {
                println!("  query property failed err={}", GetLastError());
            }

            let mut gbuf = vec![0u8; 512];
            let ok = ioctl_out(h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut gbuf);
            let geo: DISK_GEOMETRY_EX = std::ptr::read_unaligned(gbuf.as_ptr() as *const _);
            let g = geo.Geometry;
            println!(
                "  geometry ok={ok} disk_size={} cyl={} media={} tpc={} spt={} bps={} cyl_bytes={}",
                geo.DiskSize,
                g.Cylinders,
                g.MediaType,
                g.TracksPerCylinder,
                g.SectorsPerTrack,
                g.BytesPerSector,
                g.Cylinders.saturating_mul(g.TracksPerCylinder as i64)
                    .saturating_mul(g.SectorsPerTrack as i64)
                    .saturating_mul(g.BytesPerSector as i64)
            );

            let mut cbuf = vec![0u8; 64];
            let ok = ioctl_out(h, IOCTL_STORAGE_READ_CAPACITY, &mut cbuf);
            if ok {
                let cap: STORAGE_READ_CAPACITY = std::ptr::read_unaligned(cbuf.as_ptr() as *const _);
                println!(
                    "  capacity blocks={} blocklen={} disklen={}",
                    cap.NumberOfBlocks, cap.BlockLength, cap.DiskLength
                );
            } else {
                println!("  capacity failed err={}", GetLastError());
            }

            let mut lbuf2 = vec![0u8; 16];
            let ok = ioctl_out(h, IOCTL_DISK_GET_LENGTH_INFO, &mut lbuf2);
            if ok {
                let li: GET_LENGTH_INFORMATION = std::ptr::read_unaligned(lbuf2.as_ptr() as *const _);
                println!("  length_info={}", li.Length);
            } else {
                println!("  length_info failed err={}", GetLastError());
            }

            let mut lbuf = vec![0u8; 65536];
            let ok = ioctl_out(h, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &mut lbuf);
            if !ok {
                println!("  layout failed err={}", GetLastError());
            } else {
                let style = u32::from_ne_bytes(lbuf[0..4].try_into().unwrap());
                let count = u32::from_ne_bytes(lbuf[4..8].try_into().unwrap());
                println!("  layout style={style} count={count}");
                let hdr = std::mem::offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
                let stride = std::mem::size_of::<PARTITION_INFORMATION_EX>();
                for i in 0..count as usize {
                    let p = lbuf.as_ptr().add(hdr + i * stride) as *const PARTITION_INFORMATION_EX;
                    let part = std::ptr::read_unaligned(p);
                    let gpt = if part.PartitionStyle == PARTITION_STYLE_GPT {
                        format_guid(&part.Anonymous.Gpt.PartitionType)
                    } else {
                        String::new()
                    };
                    println!(
                        "    part idx={i} num={} off={} len={} style={} gpt={}",
                        part.PartitionNumber,
                        part.StartingOffset,
                        part.PartitionLength,
                        part.PartitionStyle,
                        gpt
                    );
                }
            }
            CloseHandle(h);
        }
    }

    println!("=== volumes ===");
    let mut vbuf = [0u16; 1024];
    unsafe {
        let find = FindFirstVolumeW(vbuf.as_mut_ptr(), vbuf.len() as u32);
        if find == INVALID_HANDLE_VALUE {
            println!("FindFirstVolume failed err={}", GetLastError());
        } else {
            loop {
                let name = String::from_utf16_lossy(
                    &vbuf[..vbuf.iter().position(|&c| c == 0).unwrap_or(0)],
                );
                let w = to_wide(&name);
                let trimmed = name.trim_end_matches('\\');
                let wt = to_wide(trimmed);
                // 试几种打开方式：去尾斜杠 + 0 权限；尾斜杠 + FILE_READ_ATTRIBUTES；去尾斜杠 + FILE_READ_ATTRIBUTES
                let mut h = CreateFileW(
                    wt.as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                );
                let mut mode = "trim/0";
                if h == INVALID_HANDLE_VALUE {
                    h = CreateFileW(
                        w.as_ptr(),
                        FILE_READ_ATTRIBUTES,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null_mut(),
                    );
                    mode = "trail/attr";
                }
                if h == INVALID_HANDLE_VALUE {
                    h = CreateFileW(
                        wt.as_ptr(),
                        FILE_READ_ATTRIBUTES,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null_mut(),
                    );
                    mode = "trim/attr";
                }
                if h == INVALID_HANDLE_VALUE {
                    h = CreateFileW(
                        w.as_ptr(),
                        GENERIC_READ,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null_mut(),
                    );
                    mode = "trail/read";
                }
                if h == INVALID_HANDLE_VALUE {
                    println!("  volume {name} open failed err={}", GetLastError());
                } else {
                    println!("  volume {name} opened via {mode}");
                    let mut ebuf = vec![0u8; 4096];
                    let mut ret = 0u32;
                    let ok = DeviceIoControl(
                        h,
                        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                        std::ptr::null(),
                        0,
                        ebuf.as_mut_ptr() as *mut c_void,
                        ebuf.len() as u32,
                        &mut ret,
                        std::ptr::null_mut(),
                    );
                    let mut extents = String::new();
                    if ok != 0 {
                        let vde: VOLUME_DISK_EXTENTS =
                            std::ptr::read_unaligned(ebuf.as_ptr() as *const _);
                        for i in 0..vde.NumberOfDiskExtents as usize {
                            let ext = std::ptr::read_unaligned(
                                ebuf.as_ptr()
                                    .add(std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents))
                                    .add(i * std::mem::size_of::<DISK_EXTENT>())
                                    as *const DISK_EXTENT,
                            );
                            extents.push_str(&format!(
                                "(disk={} off={} len={})",
                                ext.DiskNumber, ext.StartingOffset, ext.ExtentLength
                            ));
                        }
                    } else {
                        extents = format!("<fail err={}>", GetLastError());
                    }
                    CloseHandle(h);

                    // mount points
                    let mut pbuf = [0u16; 1024];
                    let mut preq = 0u32;
                    let mut paths = String::new();
                    if GetVolumePathNamesForVolumeNameW(
                        w.as_ptr(),
                        pbuf.as_mut_ptr(),
                        pbuf.len() as u32,
                        &mut preq,
                    ) != 0
                    {
                        let mut i = 0;
                        while i < pbuf.len() && pbuf[i] != 0 {
                            let start = i;
                            while i < pbuf.len() && pbuf[i] != 0 {
                                i += 1;
                            }
                            let s = String::from_utf16_lossy(&pbuf[start..i]);
                            paths.push_str(&format!("[{s}]"));
                            i += 1;
                        }
                    } else {
                        paths = format!("<fail err={}>", GetLastError());
                    }
                    println!("  volume {name} extents={extents} paths={paths}");
                }

                if FindNextVolumeW(find, vbuf.as_mut_ptr(), vbuf.len() as u32) == 0 {
                    println!("  (FindNext ended err={})", GetLastError());
                    break;
                }
            }
            FindVolumeClose(find);
        }
    }
}
