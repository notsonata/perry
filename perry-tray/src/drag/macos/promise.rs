//! What is dragged: one promise for each item, which the target redeems after the drop.
//!
//! Finder and some others take promises. Most apps only take files that are on the disk, and ask
//! where they are while the drag is still over them. macOS makes such an app wait for the answer,
//! and so there are only copies for those that ask.

use std::{
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{OnceLock, mpsc},
    time::Duration,
};

use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSFilePromiseProvider, NSFilePromiseProviderDelegate, NSPasteboard, NSPasteboardItem,
    NSPasteboardItemDataProvider, NSPasteboardType, NSPasteboardTypeFileURL,
};
use objc2_foundation::{
    NSArray, NSCocoaErrorDomain, NSDictionary, NSError, NSLocalizedDescriptionKey,
    NSOperationQueue, NSString, NSURL, ns_string,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeData, UTTypeDirectory, UTTypeFolder};

use super::with_main;
use crate::drag::{
    Events,
    flow::Drag,
    system::{Done, Event, Item, Locate, Save, Unsaved},
};

/// `NSUserCancelledError`: there is nothing to complain about
const USER_CANCELLED: isize = 3072;

struct Promised {
    drag: Drag,
    item: u32,
    name: String,
    events: Events,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and `Drop` is not implemented.
    #[unsafe(super(NSObject))]
    #[ivars = Promised]
    struct Promise;

    unsafe impl NSObjectProtocol for Promise {}

    unsafe impl NSFilePromiseProviderDelegate for Promise {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn name(&self, _: &NSFilePromiseProvider, _: &NSString) -> Retained<NSString> {
            NSString::from_str(&self.ivars().name)
        }

        // Called on the queue below, and returns at once: the target is told later.
        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write(
            &self,
            _: &NSFilePromiseProvider,
            url: &NSURL,
            done: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let done = done_with(done);
            let Promised {
                drag,
                item,
                ref events,
                ..
            } = *self.ivars();
            match url.path() {
                Some(path) => events.system(Event::Save(Save {
                    drag,
                    item,
                    path: PathBuf::from(path.to_string()),
                    done,
                })),
                None => done(Err(Unsaved::Failed("there is no path".to_owned()))),
            }
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn queue(&self, _: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            static QUEUE: OnceLock<Retained<NSOperationQueue>> = OnceLock::new();
            QUEUE.get_or_init(NSOperationQueue::new).clone()
        }
    }

    unsafe impl NSPasteboardItemDataProvider for Promise {
        /// Asked once, on the main thread; what is answered then, also nothing, stays.
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(
            &self,
            _: Option<&NSPasteboard>,
            provider: &NSPasteboardItem,
            kind: &NSPasteboardType,
        ) {
            let mut may_wait = None;
            with_main(|main| may_wait = main.may_wait(self.ivars().drag));
            let Some(may_wait) = may_wait else {
                return log::info!("the files are asked for too early or too late");
            };
            if let Some(url) = self.locate(may_wait) {
                // it is the provider of the promise, which has this method as well
                provider.setString_forType(&url, kind);
            }
        }
    }
);

impl Promise {
    fn locate(&self, may_wait: Duration) -> Option<Retained<NSString>> {
        let Promised { drag, item, .. } = *self.ivars();
        locate(drag, item, &self.ivars().events, may_wait)
    }
}

/// The address of an item on the disk, once it is there.
pub fn locate(
    drag: Drag,
    item: u32,
    events: &Events,
    may_wait: Duration,
) -> Option<Retained<NSString>> {
    let (told, tell) = mpsc::channel();
    events.system(Event::Locate(Locate {
        drag,
        item,
        done: Box::new(move |path| {
            let _ = told.send(path);
        }),
    }));
    let path = tell.recv_timeout(may_wait).unwrap_or_else(|e| {
        log::warn!("an app does not get the files: {e}");
        None
    });
    let path = NSString::from_str(path?.to_str()?);
    NSURL::fileURLWithPath(&path).absoluteString()
}

struct Completion(RcBlock<dyn Fn(*mut NSError)>);

// SAFETY: The handler is made for being called when the contents are there, from whichever
// thread brings them. It is called once and not used by two threads at the same time.
unsafe impl Send for Completion {}

impl Completion {
    fn call(self, error: Option<Retained<NSError>>) {
        let error = error
            .as_ref()
            .map_or(null_mut(), |error| Retained::as_ptr(error).cast_mut());
        self.0.call((error,));
    }
}

fn done_with(done: &DynBlock<dyn Fn(*mut NSError)>) -> Done {
    let done = Completion(done.copy());
    Box::new(move |result| {
        objc2::rc::autoreleasepool(|_| done.call(result.err().as_ref().map(error)));
    })
}

fn error(why: &Unsaved) -> Retained<NSError> {
    match why {
        // SAFETY: a constant of the system as the domain, and no further information
        Unsaved::Cancelled => unsafe {
            NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, USER_CANCELLED, None)
        },
        Unsaved::Failed(reason) => {
            let text = format!("The file could not be copied: {reason}.");
            let text = NSString::from_str(&text);
            // SAFETY: the description is a string, as it has to be
            unsafe {
                let info = NSDictionary::from_slices(
                    &[NSLocalizedDescriptionKey],
                    &[AsRef::<AnyObject>::as_ref(&*text)],
                );
                NSError::errorWithDomain_code_userInfo(ns_string!("Perry"), 1, Some(&info))
            }
        }
    }
}

/// The type of an item by its name. A provider only takes one that is data or a folder, and
/// would stop the program otherwise.
pub fn kind(item: &Item) -> Retained<UTType> {
    // SAFETY: constants of the system
    let (data, directory, folder) = unsafe { (UTTypeData, UTTypeDirectory, UTTypeFolder) };
    let (general, plain) = match item.folder {
        true => (directory, folder),
        false => (data, data),
    };
    let extension = Path::new(&item.name).extension().and_then(|e| e.to_str());
    let kind = extension.and_then(|extension| {
        let extension = NSString::from_str(extension);
        UTType::typeWithFilenameExtension_conformingToType(&extension, general)
    });
    let kind = kind.filter(|kind| kind.conformsToType(general));
    // an unknown ending has a type that says nothing to anybody
    let kind = kind.filter(|kind| !kind.isDynamic());
    kind.unwrap_or_else(|| plain.retain())
}

pub fn provider(
    drag: Drag,
    index: u32,
    item: &Item,
    events: &Events,
) -> Retained<NSFilePromiseProvider> {
    let promise = Promise::alloc().set_ivars(Promised {
        drag,
        item: index,
        name: item.name.clone(),
        events: events.clone(),
    });
    // SAFETY: plain `init` of NSObject
    let promise: Retained<Promise> = unsafe { msg_send![super(promise), init] };
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &kind(item).identifier(),
        ProtocolObject::from_ref(&*promise),
    );
    // The provider only has a weak reference to its delegate, but a strong one to this.
    // SAFETY: any object will do
    unsafe { provider.setUserInfo(Some(&promise)) };
    // Works like that of `NSPasteboardItem`, but is not in the documentation. A type that is
    // added in the documented way is never asked for.
    if provider.respondsToSelector(sel!(setDataProvider:forTypes:)) {
        // SAFETY: a constant of the system; the signature is that of `NSPasteboardItem`
        let _: bool = unsafe {
            let kinds = NSArray::from_slice(&[NSPasteboardTypeFileURL]);
            msg_send![&*provider, setDataProvider: &*promise, forTypes: &*kinds]
        };
    }
    provider
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::NSArray;

    use super::*;
    use crate::drag::Event as Any;

    fn item(name: &str, folder: bool) -> Item {
        let name = name.to_owned();
        Item { name, folder }
    }

    #[test]
    fn types_are_always_usable() {
        for (name, folder, expected) in [
            ("a.txt", false, "public.plain-text"),
            ("a.PNG", false, "public.png"),
            ("no ending", false, "public.data"),
            ("a.somethingunknown", false, "public.data"),
            // a package by its name, but a plain file
            ("a.app", false, "com.apple.application-file"),
            ("folder", true, "public.folder"),
            ("folder.txt", true, "public.folder"),
            ("Tool.app", true, "com.apple.application-bundle"),
            ("..", true, "public.folder"),
        ] {
            let kind = kind(&item(name, folder)).identifier().to_string();
            assert_eq!(kind, expected, "{name}");
        }
    }

    /// The method for that is not documented for promises, so it could be gone one day.
    #[test]
    fn apps_can_ask_where_the_files_are() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let provider = provider(7, 3, &item("a.txt", false), &Events(sender));
        let board = NSPasteboard::pasteboardWithUniqueName();
        let kinds = provider.writableTypesForPasteboard(&board);
        // SAFETY: our own pasteboard, which is not used after this
        unsafe {
            let _: () = msg_send![&*board, releaseGlobally];
        }
        assert!(
            kinds
                .iter()
                .any(|kind| kind.to_string() == "public.file-url")
        );

        let promise = provider.userInfo().expect("set");
        let promise = promise.downcast::<Promise>().expect("set to this");
        for (path, expected) in [
            (
                Some("/tmp/a place/a.txt"),
                Some("file:///tmp/a%20place/a.txt"),
            ),
            (None, None),
        ] {
            let answer = std::thread::scope(|scope| {
                scope.spawn(|| {
                    let Some(Any::System(Event::Locate(locate))) = receiver.blocking_recv() else {
                        panic!("not asked for");
                    };
                    assert_eq!((locate.drag, locate.item), (7, 3));
                    (locate.done)(path.map(PathBuf::from));
                });
                promise
                    .locate(Duration::from_secs(5))
                    .map(|url| url.to_string())
            });
            assert_eq!(answer.as_deref(), expected);
        }
        // it takes too long; what is there at once is still taken
        assert_eq!(promise.locate(Duration::ZERO), None);
        // nobody is left to answer
        drop(receiver);
        assert_eq!(promise.locate(Duration::from_secs(5)), None);
    }

    /// Runs the methods that AppKit calls, on a pasteboard that nobody else sees.
    #[test]
    fn a_promise_is_redeemed_at_the_place_the_target_names() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let events = Events(sender);
        let provider = provider(7, 3, &item("a.txt", false), &events);
        let delegate = provider.delegate().expect("held by the provider");
        let kind = provider.fileType();
        // SAFETY: The signature of the protocol. It is for the main thread, which tests do not
        // have, but this only reads a string that never changes.
        let name: Retained<NSString> = unsafe {
            msg_send![&*delegate, filePromiseProvider: &*provider, fileNameForType: &*kind]
        };
        assert_eq!(name.to_string(), "a.txt");

        let board = NSPasteboard::pasteboardWithUniqueName();
        let objects = NSArray::from_slice(&[ProtocolObject::<dyn NSPasteboardWriting>::from_ref(
            &*provider,
        )]);
        assert!(board.writeObjects(&objects));
        // SAFETY: our own pasteboard, which is not used after this
        unsafe {
            let _: () = msg_send![&*board, releaseGlobally];
        }

        let url = NSURL::fileURLWithPath(ns_string!("/tmp/a place/a.txt"));
        for (result, expected) in [
            (Ok(()), None),
            (Err(Unsaved::Cancelled), Some(("NSCocoaErrorDomain", 3072))),
            (
                Err(Unsaved::Failed("no space".to_owned())),
                Some(("Perry", 1)),
            ),
        ] {
            let (told, tell) = mpsc::channel();
            let block = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: null or an error that is valid during the call
                let error = unsafe { error.as_ref() };
                let error = error.map(|error| (error.domain().to_string(), error.code()));
                told.send(error).unwrap();
            });
            autoreleasepool(|_| {
                delegate.filePromiseProvider_writePromiseToURL_completionHandler(
                    &provider, &url, &block,
                );
            });
            drop(block);
            let Ok(Any::System(Event::Save(save))) = receiver.try_recv() else {
                panic!("not asked for");
            };
            assert_eq!((save.drag, save.item), (7, 3));
            assert_eq!(save.path, Path::new("/tmp/a place/a.txt"));
            // from another thread, as it happens
            std::thread::spawn(move || (save.done)(result))
                .join()
                .unwrap();
            let error = tell.try_recv().unwrap();
            let expected = expected.map(|(domain, code)| (domain.to_owned(), code));
            assert_eq!(error, expected);
        }

        // nobody is left to answer
        drop(receiver);
        let (told, tell) = mpsc::channel();
        let block = RcBlock::new(move |error: *mut NSError| {
            told.send(error.is_null()).unwrap();
        });
        delegate.filePromiseProvider_writePromiseToURL_completionHandler(&provider, &url, &block);
        assert_eq!(tell.try_recv(), Ok(false));
    }
}
