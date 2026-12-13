use std::{collections::HashMap, future::Future, io, time::Duration};
use tokio::{runtime, sync::mpsc, time};
use v8::{Global, Local, PinScope, PromiseResolver, Value};

type Settle =
    Box<dyn for<'s> FnOnce(&mut PinScope<'s, '_>, Local<'s, PromiseResolver>) -> Option<()> + Send>;
type Finish<T> =
    for<'s> fn(&mut PinScope<'s, '_>, T) -> Option<Result<Local<'s, Value>, Local<'s, Value>>>;

pub struct Completion(Global<PromiseResolver>, Settle);

impl Completion {
    pub fn resolve(self, scope: &mut PinScope<'_, '_>) -> Option<()> {
        let resolver = Local::new(scope, self.0);
        (self.1)(scope, resolver)
    }
}

pub struct Jobs {
    runtime: runtime::Runtime,
    sender: mpsc::UnboundedSender<(usize, Settle)>,
    receiver: mpsc::UnboundedReceiver<(usize, Settle)>,
    promises: HashMap<usize, (Global<PromiseResolver>, bool)>,
    next_id: usize,
}

impl Jobs {
    pub fn new() -> io::Result<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Self {
            runtime: runtime::Builder::new_current_thread()
                .enable_time()
                .enable_io()
                .build()?,
            sender,
            receiver,
            promises: HashMap::new(),
            next_id: 0,
        })
    }

    pub fn submit<T: Send + 'static>(
        &mut self,
        resolver: Global<PromiseResolver>,
        job: impl Future<Output = T> + Send + 'static,
        finish: Finish<T>,
    ) -> usize {
        self.submit_with_ref(resolver, true, job, finish)
    }

    pub fn submit_with_ref<T: Send + 'static>(
        &mut self,
        resolver: Global<PromiseResolver>,
        refed: bool,
        job: impl Future<Output = T> + Send + 'static,
        finish: Finish<T>,
    ) -> usize {
        let (id, complete) = self.defer(resolver, refed, finish);
        self.runtime.spawn(async move { complete(job.await) });
        id
    }

    pub fn defer<T: Send + 'static>(
        &mut self,
        resolver: Global<PromiseResolver>,
        refed: bool,
        finish: Finish<T>,
    ) -> (usize, impl FnOnce(T) + Send + 'static + use<T>) {
        let id = self.next_id;
        self.next_id += 1;
        self.promises.insert(id, (resolver, refed));
        let sender = self.sender.clone();
        (id, move |result| {
            let settle: Settle = Box::new(move |scope, resolver| {
                match finish(scope, result)? {
                    Ok(value) => resolver.resolve(scope, value),
                    Err(error) => resolver.reject(scope, error),
                }?;
                Some(())
            });
            let _ = sender.send((id, settle));
        })
    }

    pub fn set_ref(&mut self, id: usize, refed: bool) {
        if let Some(entry) = self.promises.get_mut(&id) {
            entry.1 = refed;
        }
    }

    pub fn handle(&self) -> runtime::Handle {
        self.runtime.handle().clone()
    }

    pub fn enter(&self) -> runtime::EnterGuard<'_> {
        self.runtime.enter()
    }

    pub fn len(&self) -> usize {
        self.promises.len()
    }

    pub fn is_pending(&self) -> bool {
        self.promises.values().any(|(_, refed)| *refed)
    }

    pub fn is_any_pending(&self) -> bool {
        !self.promises.is_empty()
    }

    pub fn poll(&mut self) {
        self.runtime.block_on(tokio::task::yield_now());
    }

    pub fn ready(&mut self) -> Option<Completion> {
        if !self.is_any_pending() {
            return None;
        }
        if self.receiver.is_empty() {
            self.poll();
        }
        let (id, settle) = self.receiver.try_recv().ok()?;
        let (resolver, _) = self.promises.remove(&id)?;
        Some(Completion(resolver, settle))
    }

    pub fn wait(&mut self, timeout: Option<Duration>) -> Option<Completion> {
        let (id, settle) = self.runtime.block_on(async {
            if let Some(timeout) = timeout {
                time::timeout(timeout, self.receiver.recv()).await.ok()?
            } else {
                self.receiver.recv().await
            }
        })?;
        let (resolver, _) = self.promises.remove(&id)?;
        Some(Completion(resolver, settle))
    }
}
