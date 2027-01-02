//! WebAssembly module, run with its time and memory counted.
use super::{Action, Engine, Event, MAX_MODULE, MAX_TEXT, Manifest, Moment};
use lazarus_extension::CONTRACT;
use wasmi::{Config, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

pub(super) const NOT_ONE: &str = "This file isn't a Lazarus extension.";
pub(super) const TOO_BIG: &str = "This extension is too big: 4 MB at most.";
const OTHER_VERSION: &str = "This extension was made for another version of Lazarus.";

const MAX_MEMORY: usize = 64 << 20;
/// Actions returned for one event.
const MAX_ANSWER: usize = 8 << 20;
/// Instructions granted to one call (about 350 per microsecond). LaTeX takes 4,000 per byte.
const FUEL: u64 = 3_000_000;
const FUEL_PER_BYTE: u64 = 15_000;
/// An event is handled outside the interface thread, and can carry a big answer from a server.
const FUEL_EVENT: u64 = 300_000_000;
const FUEL_EVENT_PER_BYTE: u64 = 1_000;

pub(super) struct Sandbox {
    store: Store<StoreLimits>,
    memory: Memory,
    reserve: TypedFunc<u32, u32>,
    send: TypedFunc<(), u64>,
    display: TypedFunc<(), u64>,
    event: TypedFunc<(), u64>,
}

fn say(e: wasmi::Error) -> String {
    if e.as_trap_code() == Some(wasmi::TrapCode::OutOfFuel) { "too slow".into() } else { e.to_string() }
}

impl Sandbox {
    pub(super) fn open(module: &[u8]) -> Result<(Manifest, Self), String> {
        if module.len() > MAX_MODULE {
            return Err(TOO_BIG.into());
        }
        let mut c = Config::default();
        c.consume_fuel(true);
        let engine = wasmi::Engine::new(&c);
        let m = Module::new(&engine, module).map_err(|_| NOT_ONE)?;
        if m.imports().next().is_some() {
            return Err("This extension asks for an access that Lazarus gives to none.".into());
        }
        // First contract, whose functions had French names.
        if m.exports().any(|e| e.name() == "lz_contrat") {
            return Err(OTHER_VERSION.into());
        }
        let limits = StoreLimitsBuilder::new().memory_size(MAX_MEMORY).table_elements(10_000).instances(1).memories(1).tables(4);
        let mut store = Store::new(&engine, strict(limits));
        store.limiter(|l| l);
        store.set_fuel(FUEL).map_err(|e| e.to_string())?;
        let i = Linker::new(&engine).instantiate_and_start(&mut store, &m).map_err(|_| "This extension doesn't start.")?;
        let contract = i.get_typed_func::<(), u32>(&store, "lz_contract").map_err(|_| NOT_ONE)?;
        if contract.call(&mut store, ()).map_err(|_| NOT_ONE)? != CONTRACT {
            return Err(OTHER_VERSION.into());
        }
        let info = i.get_typed_func::<(), u64>(&store, "lz_info").map_err(|_| NOT_ONE)?;
        let mut b = Self {
            memory: i.get_memory(&store, "memory").ok_or(NOT_ONE)?,
            reserve: i.get_typed_func(&store, "lz_reserve").map_err(|_| NOT_ONE)?,
            send: i.get_typed_func(&store, "lz_send").map_err(|_| NOT_ONE)?,
            display: i.get_typed_func(&store, "lz_display").map_err(|_| NOT_ONE)?,
            event: i.get_typed_func(&store, "lz_event").map_err(|_| NOT_ONE)?,
            store,
        };
        let r = info.call(&mut b.store, ()).map_err(|_| NOT_ONE)?;
        Ok((Manifest::read(&b.take(r, MAX_TEXT)?)?, b))
    }

    /// Text at the address (upper 32 bits) and of the length (lower 32) given by the module.
    fn take(&self, r: u64, max: usize) -> Result<String, String> {
        let (address, n) = ((r >> 32) as usize, r as u32 as usize);
        if n > max {
            return Err("text too long".into());
        }
        let o =
            address.checked_add(n).and_then(|end| self.memory.data(&self.store).get(address..end)).ok_or("address outside the module")?;
        String::from_utf8(o.to_vec()).map_err(|_| "unreadable text".into())
    }

    fn call(&mut self, f: TypedFunc<(), u64>, input: &[u8], fuel: u64) -> Result<u64, String> {
        self.store.set_fuel(fuel).map_err(say)?;
        let p = self.reserve.call(&mut self.store, input.len() as u32).map_err(say)?;
        self.memory.write(&mut self.store, p as usize, input).map_err(|e| e.to_string())?;
        f.call(&mut self.store, ()).map_err(say)
    }
}

fn strict(l: StoreLimitsBuilder) -> StoreLimits {
    l.trap_on_grow_failure(true).build()
}

impl Engine for Sandbox {
    fn text(&mut self, m: Moment, text: &str) -> Result<Option<String>, String> {
        let f = match m {
            Moment::Send => self.send,
            Moment::Display => self.display,
        };
        match self.call(f, text.as_bytes(), FUEL + FUEL_PER_BYTE * text.len() as u64)? {
            0 => Ok(None),
            r => self.take(r, MAX_TEXT).map(Some),
        }
    }

    fn event(&mut self, e: Event) -> Result<Vec<Action>, String> {
        let t = serde_json::to_vec(&e).map_err(|e| e.to_string())?;
        match self.call(self.event, &t, FUEL_EVENT + FUEL_EVENT_PER_BYTE * t.len() as u64)? {
            0 => Ok(vec![]),
            // The error must not quote what the module said: it can hold a token.
            r => serde_json::from_str(&self.take(r, MAX_ANSWER)?).map_err(|_| "unreadable answer".into()),
        }
    }
}
