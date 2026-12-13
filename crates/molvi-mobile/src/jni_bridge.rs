//! Java Native Interface (JNI) bridge for Android (Kotlin / Java apps and IME keyboards).
//! Targets package: com.molviflow.app.MolviBridge

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use molvi_core::TextRules;

/// Package prefix: com.molviflow.app.MolviBridge.version()
#[no_mangle]
pub extern "system" fn Java_com_molviflow_app_MolviBridge_version<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    let output = env
        .new_string(env!("CARGO_PKG_VERSION"))
        .expect("Couldn't create java string!");
    output.into_raw()
}

/// Package prefix: com.molviflow.app.MolviBridge.cleanText(input: String): String
#[no_mangle]
pub extern "system" fn Java_com_molviflow_app_MolviBridge_cleanText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    input: JString<'local>,
) -> jstring {
    let input_str: String = match env.get_string(&input) {
        Ok(s) => s.into(),
        Err(_) => return std::ptr::null_mut(),
    };

    let cleaned = TextRules::apply(&input_str);
    let output = env
        .new_string(cleaned)
        .expect("Couldn't create java string!");
    output.into_raw()
}

/// Package prefix: com.molviflow.app.MolviBridge.cleanFillers(input: String): String
#[no_mangle]
pub extern "system" fn Java_com_molviflow_app_MolviBridge_cleanFillers<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    input: JString<'local>,
) -> jstring {
    let input_str: String = match env.get_string(&input) {
        Ok(s) => s.into(),
        Err(_) => return std::ptr::null_mut(),
    };

    let cleaned = TextRules::clean_fillers(&input_str);
    let output = env
        .new_string(cleaned)
        .expect("Couldn't create java string!");
    output.into_raw()
}
