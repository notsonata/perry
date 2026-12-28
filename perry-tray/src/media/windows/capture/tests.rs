use std::{collections::HashSet, sync::atomic::AtomicU32};

use camera_stream::{HEADER, MOST_BYTES, Order, Picture};
use peer_link::{Config, Connection, Endpoint, Identity, Traffic};
use windows_core::GUID;

use super::{
    source::{Kind, State, source},
    *,
};
use crate::media::{
    film::{Done, Encode, Film},
    system::{Running, run},
    windows::{
        decoder::Decoder,
        foundation::both,
        frame::tests::{CORNERS, corners, is_close, seen},
    },
};

const SMALL: Size = Size::ALL[0];
const LARGE: Size = Size::ALL[1];

/// what can happen to cameras that are made up
#[derive(Default)]
struct Made {
    devices: Mutex<Vec<Device>>,
    /// which were turned on, and for which size
    opened: Mutex<Vec<(String, Size)>>,
    /// how many are on
    on: AtomicU32,
    pictures: AtomicU32,
    silent: AtomicBool,
    /// its driver does not come back
    hangs: AtomicBool,
    problem: Mutex<Option<String>>,
    busy: Arc<AtomicBool>,
}

#[derive(Clone)]
struct MadeUp(Arc<Made>);

impl Cameras for MadeUp {
    type Camera = MadeCamera;
    const PATIENCE: Duration = Duration::from_millis(400);

    fn choose(&mut self, now: Option<&str>) -> Outcome<Option<Device>> {
        Ok(choose(&self.0.devices.lock().unwrap(), now).cloned())
    }

    fn open(&self, link: &str, size: Size) -> Outcome<MadeCamera> {
        let made = self.0.clone();
        made.opened.lock().unwrap().push((link.to_owned(), size));
        assert_eq!(made.on.fetch_add(1, Relaxed), 0, "one at a time");
        Ok(MadeCamera(made))
    }

    fn is_busy(&self) -> Arc<AtomicBool> {
        self.0.busy.clone()
    }
}

struct MadeCamera(Arc<Made>);

impl Drop for MadeCamera {
    fn drop(&mut self) {
        self.0.on.fetch_sub(1, Relaxed);
    }
}

impl Camera for MadeCamera {
    type Picture = ();

    fn next(&mut self, at_most: Duration) -> Outcome<Option<()>> {
        while self.0.hangs.load(Relaxed) {
            thread::sleep(Duration::from_millis(5));
        }
        if let Some(problem) = self.0.problem.lock().unwrap().clone() {
            return Err(problem);
        }
        if self.0.silent.load(Relaxed) {
            thread::sleep(at_most);
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(10));
        Ok(Some(()))
    }
}

type Told = Arc<Mutex<Vec<Option<String>>>>;

impl MadeUp {
    fn new(links: &[&str]) -> Self {
        let made = Self(Arc::default());
        made.connect(links);
        made
    }

    fn connect(&self, links: &[&str]) {
        let devices = links.iter().map(|link| Device {
            link: (*link).to_owned(),
            name: String::new(),
        });
        *self.0.devices.lock().unwrap() = devices.collect();
    }

    /// Films in that size, which can change. Returns what is told about it, too.
    fn film(&self, size: &Arc<Mutex<Size>>) -> (Running, Told) {
        let told = Told::default();
        let trouble = {
            let told = told.clone();
            Box::new(move |problem| told.lock().unwrap().push(problem))
        };
        let (mut cameras, size) = (self.clone(), size.clone());
        let running = run("filming", trouble, move |control| {
            let made = cameras.0.clone();
            let encode = move || {
                let made = made.clone();
                move |_: &()| {
                    made.pictures.fetch_add(1, Relaxed);
                    Ok(())
                }
            };
            film_with(&mut cameras, &|| *size.lock().unwrap(), &encode, control)
        });
        (running, told)
    }

    fn is_on(&self) -> bool {
        self.0.on.load(Relaxed) > 0
    }

    fn opened(&self) -> Vec<(String, Size)> {
        self.0.opened.lock().unwrap().clone()
    }
}

fn until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn last(told: &Told) -> Option<Option<String>> {
    told.lock().unwrap().last().cloned()
}

#[test]
fn it_moves_along_with_the_size_and_the_camera() {
    let cameras = MadeUp::new(&["swd#virtual", "usb#one", "usb#two"]);
    let size = Arc::new(Mutex::new(SMALL));
    let (running, told) = cameras.film(&size);
    until("on", || last(&told) == Some(None));
    *size.lock().unwrap() = LARGE;
    until("in the other size", || cameras.opened().len() == 2);
    // another one that would be first is not taken instead
    cameras.connect(&["usb#zero", "usb#one", "usb#two"]);
    thread::sleep(LOOK_AT_DEVICE + LOOK * 3);
    assert_eq!(cameras.opened().len(), 2);
    // unplugged without a word, then with one
    cameras.connect(&["swd#virtual", "usb#two", "usb#three"]);
    until("the second one", || cameras.opened().len() == 3);
    cameras.connect(&["swd#virtual", "usb#three"]);
    *cameras.0.problem.lock().unwrap() = Some("gone".to_owned());
    until("the third one", || cameras.opened().len() == 4);
    cameras.0.problem.lock().unwrap().take();
    // the last one
    cameras.connect(&["swd#virtual"]);
    until("none", || {
        last(&told) == Some(Some("this PC has none".to_owned()))
    });
    assert!(!cameras.is_on());
    running.end(Duration::from_secs(1));
    let expected = [
        ("usb#one", SMALL),
        ("usb#one", LARGE),
        ("usb#two", LARGE),
        ("usb#three", LARGE),
    ];
    assert_eq!(
        cameras.opened(),
        expected.map(|(link, size)| (link.to_owned(), size))
    );
}

#[test]
fn it_is_off_within_a_second() {
    let cameras = MadeUp::new(&["usb#one"]);
    let size = Arc::new(Mutex::new(SMALL));
    for silent in [false, true] {
        cameras.0.silent.store(silent, Relaxed);
        let (running, _) = cameras.film(&size);
        until("on", || cameras.is_on());
        let start = Instant::now();
        assert!(running.stop().wait_over(Duration::from_secs(1)));
        println!("off after {:?}", start.elapsed());
        assert!(!cameras.is_on());
    }
}

#[test]
fn a_camera_that_hangs_holds_up_nobody() {
    let cameras = MadeUp::new(&["usb#one"]);
    let size = Arc::new(Mutex::new(SMALL));
    let (running, told) = cameras.film(&size);
    until("on", || last(&told) == Some(None));
    cameras.0.hangs.store(true, Relaxed);
    thread::sleep(LOOK);
    let start = Instant::now();
    assert!(running.stop().wait_over(Duration::from_secs(1)));
    println!("over after {:?}", start.elapsed());
    // it is not turned on a second time meanwhile
    let (running, told) = cameras.film(&size);
    let problem = Some(Some("the camera does not answer".to_owned()));
    until("told", || last(&told) == problem);
    assert_eq!(cameras.opened().len(), 1);
    cameras.0.hangs.store(false, Relaxed);
    until("on again", || last(&told) == Some(None));
    drop(running);
}

#[test]
fn it_is_told_when_no_pictures_come() {
    let cameras = MadeUp::new(&["usb#one"]);
    cameras.0.silent.store(true, Relaxed);
    let size = Arc::new(Mutex::new(SMALL));
    let (running, told) = cameras.film(&size);
    let is_told = || matches!(last(&told), Some(Some(e)) if e.starts_with("it gives no pictures"));
    until("told", is_told);
    until("off", || !cameras.is_on());
    // and it is tried again
    cameras.0.silent.store(false, Relaxed);
    until("on", || last(&told) == Some(None));
    // also later
    cameras.0.silent.store(true, Relaxed);
    until("told again", is_told);
    drop(running);
}

#[test]
fn there_are_at_most_thirty_a_second() {
    let start = Instant::now();
    for (rate, expected) in [(120, 30), (60, 30), (50, 25), (30, 30), (24, 24), (10, 10)] {
        let mut limit = Limit::default();
        let taken = (0..rate * 10).filter(|i| {
            // as uneven as they come
            let uneven = [0, 5, 2, 7, 1][*i as usize % 5];
            let time = 1_000_000 / rate * *i + uneven * 1000;
            limit.takes(start + Duration::from_micros(time))
        });
        let taken = taken.count() as i64;
        println!("{taken} of {} in ten seconds", rate * 10);
        assert!(
            (expected * 9..=expected * 10 + 60).contains(&taken),
            "{rate}: {taken}"
        );
        assert!(taken <= 302, "{rate}: {taken}");
    }
}

#[test]
fn the_format_fits_best() {
    let format = |width, height, rate, work| Format {
        width,
        height,
        rate,
        work,
    };
    let usual = [
        format(640, 480, 30, 1),
        format(1280, 720, 10, 1),
        format(1920, 1080, 5, 1),
        format(1280, 720, 30, 2),
        format(1920, 1080, 30, 2),
        format(3840, 2160, 30, 2),
    ];
    let best = |formats: &[Format], size| {
        let formats = formats.iter().map(|format| (*format, ())).collect();
        ranked(formats, size)[0].0
    };
    assert_eq!(
        best(&usual, SMALL),
        usual[3],
        "smooth, and as large as needed"
    );
    assert_eq!(best(&usual, LARGE), usual[4]);
    assert_eq!(best(&usual[..4], LARGE), usual[3], "the largest there is");
    let same = [
        format(1280, 720, 60, 0),
        format(1280, 720, 30, 2),
        format(1280, 720, 30, 0),
    ];
    assert_eq!(best(&same, SMALL), same[2], "the rate, then the work");
}

fn kind(format: GUID, width: u32, height: u32) -> IMFMediaType {
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let kind = foundation::kind().unwrap();
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        kind.SetGUID(&MF_MT_SUBTYPE, &format).unwrap();
        let progressive = MFVideoInterlace_Progressive.0 as u32;
        for (what, value) in [
            (&MF_MT_FRAME_SIZE, both(width, height)),
            (&MF_MT_FRAME_RATE, both(RATE, 1)),
            (&MF_MT_PIXEL_ASPECT_RATIO, both(1, 1)),
        ] {
            kind.SetUINT64(what, value).unwrap();
        }
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, progressive).unwrap();
        kind
    }
}

fn with(kind: IMFMediaType, values: &[(&GUID, u32)]) -> IMFMediaType {
    for (what, value) in values {
        // SAFETY: a plain call
        unsafe { kind.SetUINT32(*what, *value) }.unwrap();
    }
    kind
}

/// what another format has: for each two pixels both brightnesses and their colours
fn yuy2(picture: &Frame) -> Vec<u8> {
    let (width, height) = (picture.width, picture.height);
    let mut bytes = Vec::new();
    for y in 0..height {
        let bright = &picture.nv12[y * width..][..width];
        let colours = &picture.nv12[width * height + y / 2 * width..][..width];
        for (bright, colours) in bright.chunks(2).zip(colours.chunks(2)) {
            bytes.extend([bright[0], colours[0], bright[1], colours[1]]);
        }
    }
    bytes
}

/// Whether Windows can do this at all, which some editions cannot.
fn is_possible() -> bool {
    let is_there = foundation::Started::new().is_ok();
    if !is_there {
        println!("not tested: Media Foundation is missing");
    }
    is_there
}

/// The code for real cameras, with a source that is made up.
#[test]
fn whatever_a_camera_gives_is_understood() {
    if !is_possible() {
        return;
    }
    let _com = Com::start().unwrap();
    let _started = foundation::Started::new().unwrap();
    // red, green, blue and almost white
    let jpeg = include_bytes!("../testdata/corners.jpg");
    let of_jpeg = [
        [92, 105, 191],
        [133, 102, 74],
        [75, 195, 118],
        [218, 128, 128],
    ];
    let picture = corners(1280, 720);
    let (nv12, yuy2) = (picture.nv12.clone(), yuy2(&picture));
    let new = (&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let full = (&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32);
    let right = (&MF_MT_VIDEO_ROTATION, 90);
    let left = (&MF_MT_VIDEO_ROTATION, 270);
    let half = (&MF_MT_VIDEO_ROTATION, 180);
    let [a, b, c, d] = CORNERS;
    // the brightness of all corners from 0 to 255, and the colours likewise
    let mut wide = CORNERS;
    for [bright, colours @ ..] in &mut wide {
        *bright = 16 + (u32::from(*bright) * 219 / 255) as u8;
        for colour in colours {
            *colour = (128. + (f32::from(*colour) - 128.) * 224. / 255.).round() as u8;
        }
    }
    for (format, more, bytes, expected) in [
        (MFVideoFormat_NV12, vec![new], &nv12, CORNERS),
        (MFVideoFormat_NV12, vec![new, full], &nv12, wide),
        (MFVideoFormat_NV12, vec![new, right], &nv12, [c, a, d, b]),
        (MFVideoFormat_NV12, vec![new, half], &nv12, [d, c, b, a]),
        (MFVideoFormat_NV12, vec![new, left], &nv12, [b, d, a, c]),
        (MFVideoFormat_YUY2, vec![new], &yuy2, CORNERS),
        (MFVideoFormat_YUY2, vec![new, full], &yuy2, wide),
        (MFVideoFormat_YUY2, vec![new, right], &yuy2, [c, a, d, b]),
        (MFVideoFormat_YUY2, vec![new, half], &yuy2, [d, c, b, a]),
        (MFVideoFormat_YUY2, vec![new, left], &yuy2, [b, d, a, c]),
        (MFVideoFormat_MJPG, vec![], &jpeg.to_vec(), of_jpeg),
    ] {
        let kind = with(kind(format, 1280, 720), &more);
        let bytes = bytes.clone();
        let source = source(vec![Kind { kind, bytes }], Arc::default()).unwrap();
        let mut reader = Reader::new(&source, SMALL).unwrap();
        let picture = reader.next(Duration::from_secs(5)).unwrap().unwrap();
        let size = (picture.width, picture.height);
        let is_upright = more.contains(&right) || more.contains(&left);
        assert_eq!(size, if is_upright { (720, 1280) } else { (1280, 720) });
        let seen = seen(&picture.nv12, size);
        let is_same = seen.iter().zip(expected).all(|(a, b)| is_close(*a, b, 2));
        assert!(is_same, "{more:?}: {seen:?} {expected:?}");
        drop(reader);
        // SAFETY: a plain call
        unsafe { source.Shutdown() }.unwrap();
    }
}

#[test]
fn a_camera_of_media_foundation_can_be_silent_or_unplugged() {
    if !is_possible() {
        return;
    }
    let _com = Com::start().unwrap();
    let _started = foundation::Started::new().unwrap();
    let state = Arc::<State>::default();
    let camera = || {
        let kinds = [(640, 480), (1920, 1080), (1280, 720)].map(|(width, height)| Kind {
            kind: kind(MFVideoFormat_NV12, width, height),
            bytes: corners(width as usize, height as usize).nv12,
        });
        source(kinds.into(), state.clone()).unwrap()
    };
    let source = camera();
    let mut reader = Reader::new(&source, SMALL).unwrap();
    let picture = reader.next(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!((picture.width, picture.height), (1280, 720), "what fits");
    state.silent.store(true, Relaxed);
    // it may have some already
    let start = Instant::now();
    while reader.next(LOOK).unwrap().is_some() {
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    let start = Instant::now();
    assert!(reader.next(LOOK).unwrap().is_none());
    assert!(start.elapsed() < LOOK * 3, "it does not wait for ever");
    drop(reader);
    assert!(state.is_shut_down.swap(false, Relaxed), "it is off");

    state.silent.store(false, Relaxed);
    let source = camera();
    let mut reader = Reader::new(&source, LARGE).unwrap();
    let picture = reader.next(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!((picture.width, picture.height), (1920, 1080));
    state.unplugged.store(true, Relaxed);
    let problem = (0..20).find_map(|_| reader.next(LOOK).err());
    assert_eq!(told(&problem.unwrap()), UNPLUGGED);
    drop(reader);
    // SAFETY: a plain call
    unsafe { source.Shutdown() }.unwrap();
    assert!(state.is_shut_down.load(Relaxed));
}

#[test]
fn what_windows_says_is_put_into_words() {
    let of = |code: HRESULT| told(&Error::from(code));
    assert!(of(E_ACCESSDENIED).contains("let desktop apps access the camera"));
    assert_eq!(of(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED), UNPLUGGED);
    assert_eq!(
        of(MF_E_HW_MFT_FAILED_START_STREAMING),
        "another program uses it"
    );
    assert!(of(MF_E_INVALIDMEDIATYPE).starts_with("it cannot be used ("));
}

/// two devices that are connected, here and there
async fn connected() -> ([Endpoint; 2], [Connection; 2]) {
    let certificate = || {
        let new = webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]);
        Identity::from_pem(&new.unwrap().serialize_pem()).unwrap()
    };
    let (one, other) = (certificate(), certificate());
    let known = [other.fingerprint(), one.fingerprint()];
    let mut allowed = known.into_iter();
    let [one, other] = [one, other].map(|identity| {
        let config = Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            identity,
            allowed: HashSet::from([allowed.next().unwrap()]),
            traffic: Traffic::Background,
        };
        Endpoint::new(config).unwrap()
    });
    let address = other.local_addr().unwrap();
    let here = one.dial(address, other.fingerprint()).await.unwrap();
    let there = other.accept().await.unwrap();
    ([one, other], [here, there])
}

/// cameras of Media Foundation that are made up
#[derive(Clone)]
struct OfSource {
    state: Arc<State>,
    busy: Arc<AtomicBool>,
    opened: Arc<AtomicU32>,
}

struct SourceCamera {
    reader: Option<Reader>,
    source: IMFMediaSource,
    _started: foundation::Started,
    _com: Com,
}

impl Cameras for OfSource {
    type Camera = SourceCamera;
    const PATIENCE: Duration = Duration::from_secs(5);

    fn choose(&mut self, _: Option<&str>) -> Outcome<Option<Device>> {
        Ok(Some(Device::default()))
    }

    fn open(&self, _: &str, size: Size) -> Outcome<SourceCamera> {
        self.opened.fetch_add(1, Relaxed);
        let com = Com::start()?;
        let started = foundation::Started::new().unwrap();
        let new = (&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let kinds = Size::ALL.map(|size| Kind {
            kind: with(kind(MFVideoFormat_NV12, size.width, size.height), &[new]),
            bytes: corners(size.width as usize, size.height as usize).nv12,
        });
        let source = source(kinds.into(), self.state.clone()).unwrap();
        Ok(SourceCamera {
            reader: Some(Reader::new(&source, size).unwrap()),
            source,
            _started: started,
            _com: com,
        })
    }

    fn is_busy(&self) -> Arc<AtomicBool> {
        self.busy.clone()
    }
}

impl Camera for SourceCamera {
    type Picture = Arc<Frame>;

    fn next(&mut self, at_most: Duration) -> Outcome<Option<Arc<Frame>>> {
        let picture = self.reader.as_mut().unwrap().next(at_most);
        Ok(picture.map_err(|e| told(&e))?.map(Arc::new))
    }
}

impl Drop for SourceCamera {
    fn drop(&mut self) {
        self.reader = None;
        // SAFETY: a plain call
        unsafe { self.source.Shutdown() }.unwrap();
    }
}

/// what arrives, in order, until there are so many of that size
async fn receive(connection: &Connection, size: Size, count: usize) -> Vec<Picture> {
    let (mut order, mut pictures) = (Order::default(), Vec::new());
    while pictures.len() < count {
        let mut stream = connection.quic().accept_uni().await.unwrap();
        let bytes = stream.read_to_end(HEADER + MOST_BYTES).await.unwrap();
        let picture = Picture::decode(bytes).unwrap();
        pictures.extend(order.push(picture, Instant::now()));
        pictures.retain(|picture| picture.size == size);
    }
    pictures
}

/// All of it but the camera: one capture, an encoder for each device, and the network.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_devices_get_pictures_of_different_sizes_from_one_camera() {
    if !is_possible() {
        return;
    }
    let (_small_ends, [to_small, small]) = connected().await;
    let (_large_ends, [to_large, large]) = connected().await;
    let audience = Arc::<Audience>::default();
    let film = |connection, size| Arc::new(Film::new(connection, Arc::default(), size));
    audience.set(vec![film(to_small, SMALL), film(to_large, LARGE)]);
    let mut cameras = OfSource {
        state: Arc::default(),
        busy: Arc::default(),
        opened: Arc::default(),
    };
    let (state, opened) = (cameras.state.clone(), cameras.opened.clone());
    let running = {
        let audience = audience.clone();
        let trouble = Box::new(|problem| assert_eq!(problem, None));
        run("filming", trouble, move |control| {
            film_from(&mut cameras, &audience, control)
        })
    };
    let both = async { tokio::join!(receive(&small, SMALL, 5), receive(&large, LARGE, 5)) };
    let (small, large) = tokio::time::timeout(Duration::from_secs(20), both)
        .await
        .unwrap();
    assert_eq!(opened.load(Relaxed), 1, "one camera for both");
    assert!(running.stop().wait_over(Duration::from_secs(2)));
    assert!(state.is_shut_down.load(Relaxed));

    let _com = Com::start().unwrap();
    let _started = foundation::Started::new().unwrap();
    for (size, pictures) in [(SMALL, small), (LARGE, large)] {
        let mut decoder = Decoder::new(size).unwrap();
        assert!(pictures[0].encoded.whole);
        for picture in pictures {
            let mut shown = Vec::new();
            assert!(decoder.decode(&picture.encoded, &mut shown).unwrap());
            let seen = seen(&shown, (size.width as usize, size.height as usize));
            let is_same = seen.iter().zip(CORNERS).all(|(a, b)| is_close(*a, b, 6));
            assert!(is_same, "{size:?}: {seen:?}");
        }
    }
}

static BEGUN: AtomicU32 = AtomicU32::new(0);

/// The first one fails with its second picture, and the third one does not begin.
struct Failing(u32);

impl Encode for Failing {
    type Picture = ();

    fn start(_: Size, _: u32, _: Done) -> Outcome<Self> {
        match BEGUN.fetch_add(1, Relaxed) {
            2 => Err("it cannot".to_owned()),
            _ => Ok(Self(0)),
        }
    }

    fn set_rate(&mut self, _: u32) -> Outcome<()> {
        Ok(())
    }

    fn encode(&mut self, (): &(), _: bool) -> Outcome<()> {
        self.0 += 1;
        match self.0 {
            2 => Err("it broke".to_owned()),
            _ => Ok(()),
        }
    }
}

#[tokio::test]
async fn an_encoder_that_fails_is_replaced_and_told_if_that_fails_too() {
    let (_ends, [to, _there]) = connected().await;
    let audience = Arc::<Audience>::default();
    audience.set(vec![Arc::new(Film::new(to, Arc::default(), SMALL))]);
    let mut encoders = Encoders::<Failing>::new(audience);
    let begun = [1, 1, 2, 2].map(|expected| {
        encoders.encode(&()).unwrap();
        (BEGUN.load(Relaxed), expected)
    });
    assert!(begun.iter().all(|(begun, expected)| begun == expected));
    assert_eq!(encoders.encode(&()), Err("it cannot".to_owned()));
}

/// Prints what comes, for a PC that has one. Nothing is kept.
#[test]
#[ignore = "needs a camera, and turns it on for five seconds"]
fn the_camera_of_this_pc_gives_pictures() {
    let _ = env_logger::builder()
        .filter_level(log::LevelFilter::Debug)
        .try_init();
    let mut cameras = Real::default();
    let device = cameras.choose(None).unwrap().expect("a camera");
    for size in Size::ALL {
        let start = Instant::now();
        let mut camera = cameras.open(&device.link, size).unwrap();
        println!("{size:?}: on after {:?}", start.elapsed());
        let (mut count, mut last) = (0, None);
        while start.elapsed() < Duration::from_millis(2500) {
            if let Some(picture) = camera.next(LOOK).unwrap() {
                if count == 0 {
                    println!("the first picture after {:?}", start.elapsed());
                }
                count += 1;
                last = Some(picture);
            }
        }
        let last = last.expect("pictures");
        let bright = &last.nv12[..last.width * last.height];
        let sum: u64 = bright.iter().map(|value| u64::from(*value)).sum();
        let mean = sum / bright.len() as u64;
        println!("{count} of {} x {}, {mean} bright", last.width, last.height);
        let start = Instant::now();
        drop(camera);
        println!("off after {:?}", start.elapsed());
    }
}
