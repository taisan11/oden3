use crate::Runtime;
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use v8::{Local, PinScope, Value};

#[derive(Default)]
pub struct Deadlines {
    timers: HashMap<u64, Duration>,
    ordered: BTreeSet<(Duration, u64)>,
}

impl Deadlines {
    fn remove(&mut self, id: u64) {
        if let Some(at) = self.timers.remove(&id) {
            self.ordered.remove(&(at, id));
        }
    }

    fn insert(&mut self, id: u64, at: Duration) {
        self.remove(id);
        self.timers.insert(id, at);
        self.ordered.insert((at, id));
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = args.get(1).uint32_value(scope)?;
    let id = args.get(2).number_value(scope)? as u64;
    let delay = if op == 0 {
        Duration::try_from_secs_f64(args.get(3).number_value(scope)? / 1000.0).ok()?
    } else {
        Duration::ZERO
    };
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let now = runtime.start.elapsed();
    let output = match op {
        0 => {
            runtime.timers.insert(id, now + delay);
            now.as_millis() as f64
        }
        1 => {
            runtime.timers.remove(id);
            0.0
        }
        _ => match runtime.timers.ordered.first() {
            Some(&(at, id)) if at <= now => id as f64,
            Some(&(at, _)) => -((at - now).as_secs_f64() * 1000.0).ceil().max(1.0),
            None => 0.0,
        },
    };
    Some(v8::Number::new(scope, output).into())
}
