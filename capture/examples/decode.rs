//! Decodes an Annex B file written by the `stream` example with a Media Foundation decoder and reports what came out.

use std::mem::ManuallyDrop;

use windows::{
    core::GUID,
    Win32::{
        Media::MediaFoundation::*,
        System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED},
    },
};

fn units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |e| e - 3);
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        out.push(&data[s..end]);
    }
    out
}

fn access_units(data: &[u8], hevc: bool) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let (mut cur, mut has_picture) = (Vec::new(), false);
    for unit in units(data) {
        let (picture, first) = if hevc {
            let kind = (unit[0] >> 1) & 0x3f;
            (kind < 32, kind < 32 && unit.get(2).is_some_and(|b| b & 0x80 != 0))
        } else {
            let kind = unit[0] & 0x1f;
            ((1..=5).contains(&kind), (1..=5).contains(&kind) && unit.get(1).is_some_and(|b| b & 0x80 != 0))
        };
        if has_picture && (!picture || first) {
            out.push(std::mem::take(&mut cur));
            has_picture = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(unit);
        has_picture |= picture;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct Decoder {
    mft: IMFTransform,
    frames: u32,
    size: (u32, u32),
    luma: f64,
    last: Vec<u8>,
}

impl Decoder {
    fn pick_output(&mut self) {
        unsafe {
            for i in 0.. {
                let Ok(t) = self.mft.GetOutputAvailableType(0, i) else { break };
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    self.mft.SetOutputType(0, &t, 0).expect("set output type");
                    let packed = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    self.size = ((packed >> 32) as u32, packed as u32);
                    return;
                }
            }
            panic!("decoder offers no NV12 output");
        }
    }

    fn drain(&mut self) {
        unsafe {
            loop {
                let info = self.mft.GetOutputStreamInfo(0).expect("stream info");
                let mut data = MFT_OUTPUT_DATA_BUFFER::default();
                if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    let sample = MFCreateSample().unwrap();
                    sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1)).unwrap()).unwrap();
                    data.pSample = ManuallyDrop::new(Some(sample));
                }
                let mut status = 0u32;
                let result = self.mft.ProcessOutput(0, std::slice::from_mut(&mut data), &mut status);
                let sample = ManuallyDrop::take(&mut data.pSample);
                drop(ManuallyDrop::take(&mut data.pEvents));
                match result {
                    Ok(()) => {
                        self.frames += 1;
                        if let Some(buffer) = sample.and_then(|s| s.ConvertToContiguousBuffer().ok()) {
                            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
                            if buffer.Lock(&mut ptr, None, Some(&mut len)).is_ok() {
                                let n = ((self.size.0 * self.size.1) as usize).min(len as usize);
                                let y = std::slice::from_raw_parts(ptr, n);
                                self.luma = y.iter().step_by(97).map(|&v| v as f64).sum::<f64>() / y.iter().step_by(97).count().max(1) as f64;
                                self.last = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                                let _ = buffer.Unlock();
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return,
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.pick_output(),
                    Err(e) => panic!("process output: {e}"),
                }
            }
        }
    }
}

fn open(subtype: GUID) -> Option<IMFTransform> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut count).ok()?;
        for i in 0..count as usize {
            if let Some(a) = (*list.add(i)).as_ref() {
                let mut name = [0u16; 128];
                let mut n = 0u32;
                let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, Some(&mut n));
                println!("decoder candidate: {}", String::from_utf16_lossy(&name[..n as usize]));
            }
        }
        let mft = (0..count as usize).find_map(|i| (*list.add(i)).as_ref()?.ActivateObject::<IMFTransform>().ok());
        for i in 0..count as usize {
            std::ptr::drop_in_place(list.add(i));
        }
        CoTaskMemFree(Some(list as *const _));
        mft
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: decode <annex-b file> [last frame as NV12]");
    let data = std::fs::read(&path).expect("read");
    let first = units(&data).first().map(|u| u[0]).expect("empty stream");
    let hevc = (first >> 1) & 0x3f == 32;
    let aus = access_units(&data, hevc);
    println!("{} bytes, {}, {} access units", data.len(), if hevc { "hevc" } else { "h264" }, aus.len());
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        let subtype = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        let Some(mft) = open(subtype) else {
            println!("no synchronous Media Foundation decoder for this codec is installed");
            std::process::exit(2);
        };
        let t = MFCreateMediaType().unwrap();
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        t.SetGUID(&MF_MT_SUBTYPE, &subtype).unwrap();
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
        mft.SetInputType(0, &t, 0).expect("set input type");
        let mut d = Decoder { mft, frames: 0, size: (0, 0), luma: 0.0, last: Vec::new() };
        d.pick_output();
        d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).unwrap();
        d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).unwrap();
        for (i, au) in aus.iter().enumerate() {
            let buffer = MFCreateMemoryBuffer(au.len() as u32).unwrap();
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None).unwrap();
            std::ptr::copy_nonoverlapping(au.as_ptr(), ptr, au.len());
            buffer.Unlock().unwrap();
            buffer.SetCurrentLength(au.len() as u32).unwrap();
            let sample = MFCreateSample().unwrap();
            sample.AddBuffer(&buffer).unwrap();
            sample.SetSampleTime(i as i64 * 166_666).unwrap();
            sample.SetSampleDuration(166_666).unwrap();
            loop {
                match d.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => d.drain(),
                    Err(e) => panic!("process input: {e}"),
                }
            }
            d.drain();
        }
        d.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).unwrap();
        d.drain();
        println!("decoded {} frames of {} access units, {}x{}, mean luma of last frame {:.1}", d.frames, aus.len(), d.size.0, d.size.1, d.luma);
        if let Some(out) = std::env::args().nth(2) {
            std::fs::write(out, &d.last).expect("write the last frame (NV12)");
        }
    }
}
