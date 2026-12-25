//! Stops Lua that runs for too long.
//!
//! mlua has hooks of its own, but they switch themselves off inside
//! coroutines, where an endless loop would then freeze the desktop.

use std::{
    cell::Cell,
    ffi::c_int,
    time::{Duration, Instant},
};

use mlua::{Function, Lua, ffi, lua_State};

const CHECK_EVERY: c_int = 1000;

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static OVERRAN: Cell<bool> = const { Cell::new(false) };
}

/// New coroutines inherit this from whichever one made them.
unsafe extern "C-unwind" fn check(state: *mut lua_State, _: *mut ffi::lua_Debug) {
    if DEADLINE.get().is_some_and(|end| Instant::now() >= end) {
        OVERRAN.set(true);
        // From here every instruction fails, so a script cannot carry on by
        // catching the error with pcall.
        // SAFETY: `state` is the running Lua thread. The error unwinds past
        // this frame, which holds nothing that needs dropping.
        unsafe {
            ffi::lua_sethook(state, Some(check), ffi::LUA_MASKCOUNT, 1);
            ffi::luaL_error(state, c"ran for too long".as_ptr());
        }
    }
}

unsafe extern "C-unwind" fn install(state: *mut lua_State) -> c_int {
    // SAFETY: called by Lua, with its own running thread.
    unsafe { ffi::lua_sethook(state, Some(check), ffi::LUA_MASKCOUNT, CHECK_EVERY) };
    0
}

pub(crate) struct Limit(mlua::RegistryKey);

impl Limit {
    pub fn new(lua: &Lua) -> mlua::Result<Self> {
        // SAFETY: `install` takes nothing from the stack and leaves nothing.
        let install = unsafe { lua.create_c_function(install)? };
        Ok(Self(lua.create_registry_value(install)?))
    }

    /// Runs `work`, and says whether it had to be stopped.
    pub fn run<T>(
        &self,
        lua: &Lua,
        time: Duration,
        work: impl FnOnce() -> mlua::Result<T>,
    ) -> (mlua::Result<T>, bool) {
        let ready = lua
            .registry_value::<Function>(&self.0)
            .and_then(|install| install.call::<_, ()>(()));
        if let Err(error) = ready {
            return (Err(error), false);
        }
        OVERRAN.set(false);
        DEADLINE.set(Some(Instant::now() + time));
        let result = work();
        DEADLINE.set(None);
        (result, OVERRAN.get())
    }
}
