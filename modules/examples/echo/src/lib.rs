use byte_sdk::{Context, Error};

pub fn echo(ctx: &mut Context<'_>) -> Result<(), Error> {
    ctx.reply(ctx.args())
}

byte_sdk::module!("echo", echo);
