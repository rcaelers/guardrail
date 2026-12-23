#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
enum Parameters {
    Default,
    AlternateProduct { product: u8, limit: u8, offset: u8 },
}

#[derive(Arbitrary, Debug)]
struct Request {
    product_group: u8,
    endpoint: u8,
    identity: u8,
    parameters: Parameters,
    public_read: bool,
    // Appended so existing short inputs keep selecting the original modes.
    workflow: u8,
}

fuzz_target!(|request: Request| {
    let parameters = match request.parameters {
        Parameters::Default => None,
        Parameters::AlternateProduct {
            product,
            limit,
            offset,
        } => Some((product, limit, offset)),
    };
    if request.public_read {
        web::fuzz_public_reads(request.endpoint, request.identity, parameters);
        return;
    }
    let mode = request.workflow % 4;
    if mode == 1 || mode == 2 {
        web::fuzz_workflow(
            mode,
            request.product_group,
            request.endpoint,
            request.identity,
            parameters,
        );
        return;
    }
    web::fuzz_rest_authorization(
        request.product_group,
        request.endpoint,
        request.identity,
        parameters,
    );
});
