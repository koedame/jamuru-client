#[path = "../tests/common/fake_signaling.rs"]
mod fake_signaling;

fn main() {
    let address = std::env::args()
        .nth(1)
        .expect("give the address to listen on")
        .parse()
        .expect("an ip:port");
    let server = fake_signaling::FakeSignaling::start_at(address);
    println!("signaling on {}", server.url());
    loop {
        std::thread::park();
    }
}
