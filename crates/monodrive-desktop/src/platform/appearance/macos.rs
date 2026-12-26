use super::Emitter;
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSOperationQueue, NSUserDefaults, ns_string,
};
use std::io;
use std::ptr::NonNull;
use std::sync::Arc;

pub(crate) struct Watch {
    emitter: Arc<Emitter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    queue: Retained<NSOperationQueue>,
}

// SAFETY: `observer` is an opaque token that is only retained, released and
// given back to the notification center, all of which work from any thread.
unsafe impl Send for Watch {}

pub(crate) fn watch(changed: impl Fn(bool) + Send + Sync + 'static) -> io::Result<Watch> {
    let emitter = Arc::new(Emitter::new(changed));
    let queue = NSOperationQueue::new();
    queue.setMaxConcurrentOperationCount(1);

    let on_change = Arc::clone(&emitter);
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        if !on_change.stopped() {
            on_change.emit(autoreleasepool(|_| is_light()));
        }
    });

    let observer = autoreleasepool(|_| {
        let center = NSDistributedNotificationCenter::defaultCenter();
        // SAFETY: `block` captures only `Arc<Emitter>` (Send + Sync), `queue`
        // is a valid serial `NSOperationQueue`, and `observer` is removed in `Drop`.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(ns_string!("AppleInterfaceThemeChangedNotification")),
                None,
                Some(&queue),
                &block,
            )
        }
    });

    let initial = Arc::clone(&emitter);
    let seed = RcBlock::new(move || {
        if !initial.stopped() {
            initial.emit(autoreleasepool(|_| is_light()));
        }
    });
    // SAFETY: `seed` captures only `Arc<Emitter>` (Send + Sync).
    unsafe {
        queue.addOperationWithBlock(&seed);
    }

    Ok(Watch {
        emitter,
        observer,
        queue,
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.emitter.stop();
        autoreleasepool(|_| {
            let center = NSDistributedNotificationCenter::defaultCenter();
            let observer: &AnyObject = self.observer.as_ref();
            // SAFETY: `self.observer` was returned by `addObserverForName:object:queue:usingBlock:`.
            unsafe {
                center.removeObserver(observer);
            }
        });
        self.queue.cancelAllOperations();
    }
}

fn is_light() -> bool {
    let style = NSUserDefaults::standardUserDefaults()
        .stringForKey(ns_string!("AppleInterfaceStyle"))
        .map(|s| s.to_string());
    !style.is_some_and(|s| s.eq_ignore_ascii_case("dark"))
}
