//! Same macro as the crates.io `windows-link`, but resolved against Microsoft's prebuilt import library.
//! The original needs `raw-dylib`, which on the "gnu" toolchain needs an assembler rustup does not ship.
#![no_std]
extern crate windows_x86_64_gnu;

#[macro_export]
macro_rules! link {
    ($library:literal $abi:literal ordinal($ordinal:literal) fn $name:ident($($params:tt)*) $(-> $ret:ty)?) => (
        #[link(name = "windows.0.53.0")]
        unsafe extern $abi {
            pub fn $name($($params)*) $(-> $ret)?;
        }
        #[allow(non_camel_case_types)]
        pub type $name = unsafe extern $abi fn($($params)*) $(-> $ret)?;
    );
    ($library:literal $abi:literal $($link_name:literal)? fn $name:ident($($params:tt)*) $(-> $ret:ty)?) => (
        #[link(name = "windows.0.53.0")]
        unsafe extern $abi {
            $(#[link_name=$link_name])?
            pub fn $name($($params)*) $(-> $ret)?;
        }
        #[allow(non_camel_case_types)]
        pub type $name = unsafe extern $abi fn($($params)*) $(-> $ret)?;
    )
}