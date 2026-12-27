use std::path::Path;

use super::AudioDeviceId;

pub(crate) const PROC_ASOUND: &str = "/proc/asound";

const NAMES_THAT_WRITE_TO_THE_CARD: [&str; 4] = ["hw:", "front:", "surround", "iec958:"];

pub(crate) fn writes_straight_to_full_speed_usb(
    proc_asound: &Path,
    device: &AudioDeviceId,
) -> bool {
    let name = device.0.strip_prefix("alsa:").unwrap_or(&device.0);
    if !NAMES_THAT_WRITE_TO_THE_CARD
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return false;
    }
    let Some(card) = card_directory(name) else {
        return false;
    };
    std::fs::read_to_string(proc_asound.join(card).join("stream0")).is_ok_and(|stream| {
        stream
            .lines()
            .next()
            .is_some_and(|device_line| device_line.contains(", full speed :"))
    })
}

fn card_directory(name: &str) -> Option<String> {
    let (_, arguments) = name.split_once(':')?;
    let card = arguments.split(',').next()?.trim_start_matches("CARD=");
    Some(match card.parse::<u32>() {
        Ok(number) => format!("card{number}"),
        Err(_) => card.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_with_card(directory: &str, speed: &str) -> tempfile::TempDir {
        let proc_asound = tempfile::tempdir().unwrap();
        let card = proc_asound.path().join(directory);
        std::fs::create_dir(&card).unwrap();
        std::fs::write(
            card.join("stream0"),
            format!(
                "SPACETOUCH USB Audio at usb-5310400.usb-1, {speed} speed : USB Audio\n\nPlayback:\n"
            ),
        )
        .unwrap();
        proc_asound
    }

    fn found(proc_asound: &tempfile::TempDir, id: &str) -> bool {
        writes_straight_to_full_speed_usb(proc_asound.path(), &AudioDeviceId(id.to_string()))
    }

    #[test]
    fn when_a_full_speed_usb_card_is_opened_by_a_name_that_writes_to_it_it_is_found() {
        let proc_asound = proc_with_card("Audio", "full");

        for id in [
            "alsa:hw:CARD=Audio,DEV=0",
            "alsa:front:CARD=Audio,DEV=0",
            "alsa:surround21:CARD=Audio,DEV=0",
            "alsa:iec958:CARD=Audio,DEV=0",
        ] {
            assert!(found(&proc_asound, id), "{id}");
        }
    }

    #[test]
    fn when_a_full_speed_usb_card_is_named_by_its_number_it_is_found() {
        let proc_asound = proc_with_card("card1", "full");

        assert!(found(&proc_asound, "alsa:hw:1,0"));
    }

    #[test]
    fn when_the_usb_card_is_high_speed_it_is_not_found() {
        let proc_asound = proc_with_card("Audio", "high");

        assert!(!found(&proc_asound, "alsa:hw:CARD=Audio,DEV=0"));
    }

    #[test]
    fn when_the_card_is_reached_through_a_plugin_it_is_not_found() {
        let proc_asound = proc_with_card("Audio", "full");

        for id in [
            "alsa:plughw:CARD=Audio,DEV=0",
            "alsa:default:CARD=Audio",
            "alsa:sysdefault:CARD=Audio",
            "alsa:dmix:CARD=Audio,DEV=0",
            "alsa:pipewire",
        ] {
            assert!(!found(&proc_asound, id), "{id}");
        }
    }

    #[test]
    fn when_the_card_is_not_a_usb_one_it_is_not_found() {
        let proc_asound = tempfile::tempdir().unwrap();

        assert!(!found(&proc_asound, "alsa:hw:CARD=Codec,DEV=0"));
    }
}
