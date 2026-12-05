use futures_channel::oneshot;
use futures_util::FutureExt;
use std::{
	future::Future,
	io,
	os::raw::c_void,
	pin::Pin,
	task::{
		Context,
		Poll,
	},
};

use crate::{
	error::Error,
	ffi,
	inner::EventedService,
};

#[allow(clippy::borrowed_box)]
fn box_raw<T>(ptr: &mut Box<T>) -> *mut c_void {
	ptr.as_mut() as *mut T as *mut c_void
}

type CallbackContext<T> = Option<oneshot::Sender<io::Result<T>>>;

struct Inner<S: EventedService, T> {
	service: S,
	receiver: oneshot::Receiver<io::Result<T>>,
}

#[must_use = "futures do nothing unless polled"]
pub(crate) struct ServiceFuture<S: EventedService, T>(Option<Inner<S, T>>);

impl<S: EventedService, T> ServiceFuture<S, T> {
	pub(crate) unsafe fn run_callback<F>(
		context: *mut c_void,
		error_code: ffi::DNSServiceErrorType,
		f: F,
	) where
		F: FnOnce() -> io::Result<T>,
		T: ::std::fmt::Debug,
	{
		let sender = context as *mut CallbackContext<T>;
		let sender: &mut CallbackContext<T> = unsafe { &mut *sender };
		// libdns_sd invokes a record's callback again if the daemon connection
		// is lost or a unique record later conflicts. Only the first invocation
		// has a waiting receiver; ignore subsequent calls instead of panicking
		// across the C FFI boundary.
		let Some(sender) = sender.take() else {
			return;
		};

		let data = Error::from(error_code)
			.map_err(io::Error::from)
			.and_then(|()| f());

		let _ = sender.send(data);
	}

	/// Creates a future and returns the callback context to the caller so it
	/// can be kept alive for the lifetime of the underlying registration/record.
	pub(crate) fn new_with<R, F>(
		service: S,
		f: F,
	) -> io::Result<(Self, R, Box<dyn std::any::Any + Send + Sync>)>
	where
		F: FnOnce(*mut c_void) -> Result<R, Error>,
		T: Send + Sync + 'static,
	{
		let (sender, receiver) = oneshot::channel::<io::Result<T>>();
		let mut sender = Box::new(Some(sender));

		let res = f(box_raw(&mut sender))?;

		Ok((Self(Some(Inner { service, receiver })), res, sender))
	}
}

impl<S: EventedService, T> Future for ServiceFuture<S, T> {
	type Output = io::Result<(S, T)>;

	fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
		let this = self.get_mut();
		match &mut this.0 {
			None => Poll::Pending, // can only get ready once.
			Some(inner) => {
				inner.service.poll_service(cx)?;
				let item =
					futures_core::ready!(inner.receiver.poll_unpin(cx)).expect("send can't die")?;
				Poll::Ready(Ok((this.0.take().unwrap().service, item)))
			},
		}
	}
}
